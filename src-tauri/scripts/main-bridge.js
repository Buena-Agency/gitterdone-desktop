// Injected into the main window BEFORE the live web app loads (Tauri
// `initialization_script`). This is the Tauri equivalent of Electron's
// contextBridge preload: it defines the window.gd* globals the web app looks
// for, routing each to a Rust command via the globally-exposed Tauri API.
//
// `window.__TAURI__` is present because tauri.conf.json sets
// `app.withGlobalTauri: true`, and the capability's `remote.urls` block lists
// app.gitterdone.org so this remote page is allowed to call our commands.
(function () {
  var T = window.__TAURI__;
  // If the Tauri API isn't present we're in a plain browser tab — every call
  // below must be a safe no-op, exactly like the Electron preload in a browser.
  var invoke = T && T.core && T.core.invoke ? T.core.invoke : function () {
    return Promise.reject(new Error("Desktop bridge unavailable"));
  };
  var listen = T && T.event && T.event.listen ? T.event.listen : function () { return Promise.resolve(); };
  function send(command, args) {
    try { Promise.resolve(invoke(command, args)).catch(function () {}); } catch (_e) {}
  }

  var GD_VERSION = typeof window.__GD_SHELL_VERSION__ === "string" ? window.__GD_SHELL_VERSION__ : "";

  try {
    // Marks that we're inside the desktop shell.
    window.gdDesktop = true;
    // The user started a timer → surface the Focus pill.
    window.gdFocusStarted = function (taskId) {
      send("gd_focus_started", { taskId: typeof taskId === "string" ? taskId : "" });
    };
    // The app painted its first real screen → drop the branded splash.
    window.gdAppReady = function () { send("gd_app_ready"); };
    // Forward a diagnostic line to the shell's stdout / gd-session.log.
    window.gdLog = function (m) { send("gd_log", { msg: String(m) }); };
    // Unread notifications → the counter on the app icon (0 clears it). Only a
    // change reaches the shell: the web app reports again on every re-render.
    var lastBadge = -1;
    window.gdSetBadge = function (count) {
      var n = Math.floor(Number(count));
      n = isFinite(n) && n > 0 ? Math.min(n, 9999) : 0;
      if (n === lastBadge) return;
      lastBadge = n;
      send("gd_set_badge", { count: n });
    };
    // The OS-wide "Create task" shortcuts, replaced as a whole ("" = a slot left empty). The web
    // app calls this at start-up and on every change; the shell opens /quick-task when one is
    // pressed. gdSetQuickTaskShortcut is the one-shortcut form older web builds call.
    window.gdSetQuickTaskShortcuts = function (accelerators) {
      var list = Array.isArray(accelerators) ? accelerators.slice(0, 2) : [];
      send("gd_set_quick_task_shortcuts", {
        accelerators: list.map(function (a) { return typeof a === "string" ? a.slice(0, 64) : ""; }),
      });
    };
    window.gdSetQuickTaskShortcut = function (accelerator) {
      window.gdSetQuickTaskShortcuts([accelerator]);
    };
    // The shell's own version, so the web app's build badge can show it.
    window.gdVersion = GD_VERSION;
    // The web app offers "Record my screen" in the shell only when this is true.
    // Windows only (WebView2 brings its own screen picker). macOS stays unset
    // until getDisplayMedia has been proven in a packaged WKWebView build.
    if (/^Win/.test(navigator.platform)) window.gdCanRecord = true;
    // The web app offers passkeys (Touch ID) in the shell only when this is true (passkeys.rs).
    if (window.__GD_PASSKEYS__ === true) window.gdPasskeys = true;
  } catch (_e) { /* ignore */ }

  // ---- Notifications (macOS) ------------------------------------------------
  // WKWebView's own Notification refuses its permission request, so the page gets one
  // that shows macOS notifications through the shell. It covers what the web app uses:
  // permission, requestPermission(), title, body, tag, close(), onclick and onerror.
  // Set by the shell on macOS only: the permission as it was at launch.
  var permission = window.__GD_NOTIFICATIONS__;
  if (permission === "granted" || permission === "denied" || permission === "default") {
    var shown = {}; // tag -> the page's notification, for its click
    var tags = 0;
    var seen = function (next) {
      if (next === "granted" || next === "denied" || next === "default") permission = next;
      return permission;
    };
    var GDNotification = function (title, options) {
      if (!(this instanceof GDNotification)) throw new TypeError("Use new Notification()");
      var self = this;
      options = options || {};
      self.title = String(title);
      self.body = options.body == null ? "" : String(options.body);
      self.tag = options.tag ? String(options.tag) : "gd-" + Date.now() + "-" + (++tags);
      self.onclick = self.onerror = self.onclose = self.onshow = null;
      shown[self.tag] = self;
      Promise.resolve().then(function () {
        if (permission !== "granted") throw new Error("Notifications are off");
        return invoke("gd_notify", { tag: self.tag, title: self.title, body: self.body });
      }).then(function () {
        if (typeof self.onshow === "function") self.onshow({ target: self });
      }).catch(function () {
        if (shown[self.tag] === self) delete shown[self.tag];
        if (typeof self.onerror === "function") self.onerror({ target: self });
      });
    };
    GDNotification.prototype.close = function () {
      if (shown[this.tag] !== this) return; // closed already, or replaced by a newer one
      delete shown[this.tag];
      send("gd_close_notification", { tag: this.tag });
      if (typeof this.onclose === "function") this.onclose({ target: this });
    };
    GDNotification.requestPermission = function (callback) {
      return Promise.resolve(invoke("gd_request_notifications")).then(seen).then(function (p) {
        if (typeof callback === "function") callback(p);
        return p;
      });
    };
    Object.defineProperty(GDNotification, "permission", { get: function () { return permission; } });
    try {
      Object.defineProperty(window, "Notification", { value: GDNotification, configurable: true, writable: true });
      // Turned on or off in System Settings, or since launch when the page reloads.
      var recheck = function () {
        Promise.resolve(invoke("gd_notification_permission")).then(seen).catch(function () {});
      };
      recheck();
      window.addEventListener("focus", recheck);
      // The shell has already brought the window forward.
      Promise.resolve(listen("gd-notification-click", function (event) {
        var one = shown[event && event.payload];
        if (one && typeof one.onclick === "function") one.onclick({ target: one, preventDefault: function () {} });
      })).catch(function () {});
    } catch (_e) { /* the page keeps WKWebView's own */ }

    // Apple push (push.rs), which reaches this Mac while the app is quit. The web app asks
    // for the token and registers it for the signed-in account, as it does in the iOS app.
    window.gdPush = {
      register: function () { return Promise.resolve(invoke("gd_push_register")); },
      unregister: function () { return Promise.resolve(invoke("gd_push_unregister")); },
    };
    // A clicked one: the running page opens the task itself (the event the iOS app uses);
    // a link, or no page to take it, loads the address. Asked on load too: the click may
    // have started the app.
    var openPush = function (running) {
      Promise.resolve(invoke("gd_push_take_open")).then(function (to) {
        if (!to) return;
        if (to.link) return window.location.assign(to.link);
        var detail = {};
        var query = [];
        if (to.task) { detail.task = to.task; query.push("task=" + encodeURIComponent(to.task)); }
        if (typeof to.workspace === "string") { detail.workspace = to.workspace; query.push("workspace=" + encodeURIComponent(to.workspace)); }
        var taken = running && !window.dispatchEvent(new CustomEvent("gitterdone:push-open", { detail: detail, cancelable: true }));
        if (!taken) window.location.assign("/?" + query.join("&"));
      }).catch(function () {});
    };
    openPush(false);
    try { Promise.resolve(listen("gd-push-open", function () { openPush(true); })).catch(function () {}); } catch (_e) {}
  }

  // Detect when the app has rendered its first REAL screen (logged-in app or
  // login page — not the bare "Loading…" splash) and tell the shell to drop the
  // branded splash exactly then. Mirrors the Electron preload's MutationObserver
  // so it works even when the page JS is served stale from the service worker.
  (function watchAppReady() {
    var done = false;
    function ready(why) {
      if (done) return;
      done = true;
      try { observer.disconnect(); } catch (_e) {}
      send("gd_app_ready");
      send("gd_log", { msg: "[gd-ready] " + why });
    }
    function check() {
      if (done || !document.body) return;
      var hasChrome = !!document.querySelector(
        'nav, header, main, form, button, a[href], [role="navigation"], [data-app-shell]'
      );
      if (hasChrome) ready("app chrome detected");
    }
    var observer = new MutationObserver(check);
    function begin() {
      try { observer.observe(document.documentElement, { childList: true, subtree: true }); } catch (_e) {}
      check();
    }
    if (document.readyState === "loading") window.addEventListener("DOMContentLoaded", begin);
    else begin();
    // Deliberately no blind timeout — if chrome never appears the page is genuinely
    // stuck and the main process self-heals instead of revealing a frozen "Loading…".
  })();

  // ---- "Update ready" toast -------------------------------------------------
  // The shell advertises an available update; downloading starts only on click.
  // Build a small bottom-left toast with an explicit update button (the page is
  // a remote site we don't own, so the toast is injected here).
  var UPDATE_TOAST_ID = "__gd_update_toast";
  function showUpdateToast() {
    if (!document.body || document.getElementById(UPDATE_TOAST_ID)) return;
    var toast = document.createElement("div");
    toast.id = UPDATE_TOAST_ID;
    toast.style.cssText = [
      "position:fixed", "bottom:20px", "left:20px", "z-index:2147483647",
      "display:flex", "align-items:center", "gap:12px", "max-width:320px",
      "padding:11px 12px 11px 14px", "background:#262624", "color:#f5f5f4",
      "border:1px solid rgba(255,255,255,0.10)", "border-radius:11px",
      "box-shadow:0 8px 28px rgba(0,0,0,0.45)",
      "font:13px/1.35 -apple-system,system-ui,'Segoe UI',sans-serif",
      "opacity:0", "transform:translateY(8px)",
      "transition:opacity .2s ease, transform .2s ease",
    ].join(";");
    var msg = document.createElement("span");
    msg.textContent = "A new desktop version is available. Save your work before updating.";
    msg.style.cssText = "flex:1";
    var btn = document.createElement("button");
    btn.textContent = "Update & Relaunch";
    btn.style.cssText = [
      "flex:none", "cursor:pointer", "border:none", "border-radius:7px",
      "padding:7px 11px", "background:#FBBF24", "color:#1B1B1A",
      "font-weight:600", "font-size:12px", "white-space:nowrap",
    ].join(";");
    var installing = false;
    btn.addEventListener("click", function () {
      if (installing) return;
      installing = true;
      btn.textContent = "Updating…";
      btn.disabled = true;
      dismiss.disabled = true;
      Promise.resolve().then(function () {
        return invoke("gd_quit_and_install");
      }).then(function () {
        btn.textContent = "Restarting…";
      }).catch(function () {
        // Do not reflect native/provider errors into the remote page.
        msg.textContent = "The update could not be installed. Your current app is still running.";
        btn.textContent = "Try update again";
        btn.disabled = false;
        dismiss.disabled = false;
        installing = false;
      });
    });
    var dismiss = document.createElement("button");
    dismiss.textContent = "✕";
    dismiss.setAttribute("aria-label", "Dismiss");
    dismiss.style.cssText = [
      "flex:none", "cursor:pointer", "border:none", "background:transparent",
      "color:rgba(245,245,244,0.55)", "font-size:13px", "padding:2px 4px", "line-height:1",
    ].join(";");
    dismiss.addEventListener("click", function () { if (!installing) toast.remove(); });
    toast.append(msg, btn, dismiss);
    document.body.appendChild(toast);
    requestAnimationFrame(function () {
      toast.style.opacity = "1";
      toast.style.transform = "translateY(0)";
    });
  }
  try {
    Promise.resolve(listen("gd-update-ready", function () {
      if (document.body) showUpdateToast();
      else window.addEventListener("DOMContentLoaded", showUpdateToast);
    })).catch(function () {});
  } catch (_e) { /* ignore */ }

  // ---- macOS drag strip -----------------------------------------------------
  // The main window uses the Overlay title-bar style (traffic lights float over
  // dark content), which removes the OS drag handle. Re-add an invisible strip
  // across the top that drags the window via Tauri's startDragging(), starting
  // past the traffic-light buttons so Close/Minimize/Zoom stay clickable.
  if (navigator.platform.indexOf("Mac") === 0 || /Mac/.test(navigator.userAgent)) {
    var DRAG_BAR_ID = "__gd_dragbar";
    function addDragBar() {
      if (!document.body || document.getElementById(DRAG_BAR_ID)) return;
      var bar = document.createElement("div");
      bar.id = DRAG_BAR_ID;
      bar.style.cssText = [
        "position:fixed", "top:0", "left:78px", "right:0", "height:30px",
        "background:transparent", "z-index:2147483647",
      ].join(";");
      bar.setAttribute("data-tauri-drag-region", "");
      bar.addEventListener("mousedown", function (e) {
        // Left button only; let the OS handle the window drag.
        if (e.button !== 0) return;
        try {
          var w = window.__TAURI__.window.getCurrentWindow();
          Promise.resolve(e.detail === 2 ? w.toggleMaximize() : w.startDragging()).catch(function () {});
        } catch (_e) {}
      });
      document.body.appendChild(bar);
    }
    window.addEventListener("DOMContentLoaded", addDragBar);
    window.addEventListener("focus", addDragBar);
  }
})();

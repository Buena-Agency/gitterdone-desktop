//! Apple push notifications on macOS: Gitterdone sends to this Mac through Apple, so they arrive while
//! the app is quit. The page asks for the Mac's token (window.gdPush in main-bridge.js) and registers it
//! for the signed-in account, as the iOS app's page does. It needs a build signed with a provisioning
//! profile (tauri.push.conf.json); any other build gets no token, and the page shows notifications itself.
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, Imp, Sel};
use objc2::{class, ffi, msg_send, sel};
use objc2_foundation::{NSData, NSDictionary, NSError, NSString};
use std::sync::Mutex;
use std::time::Duration;
use tauri::async_runtime::Sender;
use tauri::{AppHandle, Emitter, Manager};

/// Everyone waiting for the answer to a registration.
static WAITING: Mutex<Vec<Sender<Option<String>>>> = Mutex::new(Vec::new());
/// What the last clicked notification opens, until the page takes it (it may still be loading).
static OPEN: Mutex<Option<Target>> = Mutex::new(None);

#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct Target {
    pub task: Option<String>,
    /// "" is the default workspace; None when the notification named none.
    pub workspace: Option<String>,
    pub link: Option<String>,
}

fn answer(token: Option<String>) {
    for waiting in WAITING.lock().unwrap().drain(..) {
        let _ = waiting.try_send(token.clone());
    }
}

extern "C-unwind" fn did_register(_this: &AnyObject, _cmd: Sel, _app: &AnyObject, token: &NSData) {
    answer(Some(token.to_vec().iter().map(|byte| format!("{byte:02x}")).collect()));
}

extern "C-unwind" fn did_fail(_this: &AnyObject, _cmd: Sel, _app: &AnyObject, _error: &NSError) {
    answer(None);
}

fn shared_app() -> Retained<AnyObject> {
    // SAFETY: NSApplication's sharedApplication returns the app object, which lives as long as the app.
    unsafe { msg_send![class!(NSApplication), sharedApplication] }
}

/// Once, during setup (on the main thread). macOS gives the token to the app's delegate, which is tao's
/// and has no hook for it, so the two methods are added to its class. They replace none of tao's.
pub fn install() {
    let app = shared_app();
    // SAFETY: the delegate is read on the main thread, and both functions have the signature AppKit calls
    // these selectors with: void, self, _cmd and two objects ("v@:@@").
    unsafe {
        let delegate: Option<Retained<AnyObject>> = msg_send![&*app, delegate];
        let Some(delegate) = delegate else { return };
        let class = delegate.class() as *const AnyClass as *mut AnyClass;
        let register: extern "C-unwind" fn(&AnyObject, Sel, &AnyObject, &NSData) = did_register;
        let fail: extern "C-unwind" fn(&AnyObject, Sel, &AnyObject, &NSError) = did_fail;
        let types = c"v@:@@".as_ptr();
        ffi::class_addMethod(
            class,
            sel!(application:didRegisterForRemoteNotificationsWithDeviceToken:),
            std::mem::transmute::<extern "C-unwind" fn(&AnyObject, Sel, &AnyObject, &NSData), Imp>(register),
            types,
        );
        ffi::class_addMethod(
            class,
            sel!(application:didFailToRegisterForRemoteNotificationsWithError:),
            std::mem::transmute::<extern "C-unwind" fn(&AnyObject, Sel, &AnyObject, &NSError), Imp>(fail),
            types,
        );
    }
}

/// This Mac's token, or None when Apple gives none (this build can't have one, or no connection).
pub async fn register(app: &AppHandle) -> Option<String> {
    let (tx, mut rx) = tauri::async_runtime::channel(1);
    WAITING.lock().unwrap().push(tx);
    let asked = app.run_on_main_thread(|| {
        // SAFETY: called on the main thread; takes nothing and returns nothing.
        unsafe { msg_send![&*shared_app(), registerForRemoteNotifications] }
    });
    if asked.is_err() {
        return None;
    }
    // Offline, macOS may answer only once it is connected.
    std::thread::spawn(|| {
        std::thread::sleep(Duration::from_secs(20));
        answer(None);
    });
    rx.recv().await.flatten()
}

/// Nobody is signed in: Apple stops delivering to this Mac.
pub fn unregister(app: &AppHandle) {
    let _ = app.run_on_main_thread(|| {
        // SAFETY: as in register.
        unsafe { msg_send![&*shared_app(), unregisterForRemoteNotifications] }
    });
}

/// A push was clicked: keep what it opens and tell the page, which takes it now or when it has loaded.
pub fn clicked(app: &AppHandle, info: &NSDictionary) {
    let text = |key: &str| -> Option<String> {
        info.objectForKey(&NSString::from_str(key))?.downcast::<NSString>().ok().map(|value| value.to_string())
    };
    let Some(target) = crate::security::push_target(text("taskId"), text("workspace"), text("link")) else { return };
    *OPEN.lock().unwrap() = Some(target);
    if app.get_webview_window("main").is_some() {
        let _ = app.emit_to("main", "gd-push-open", ());
    }
}

pub fn take_open() -> Option<Target> {
    OPEN.lock().unwrap().take()
}

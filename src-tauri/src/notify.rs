//! System notifications for the page on macOS. WKWebView has a `Notification` constructor but refuses its
//! permission request, so scripts/main-bridge.js replaces it with one that calls here. Windows needs none
//! of this: WebView2 shows the page's own notifications.
use objc2::rc::Retained;
use objc2::runtime::{Bool, ProtocolObject};
use objc2::{define_class, msg_send, AnyThread, DefinedClass};
use objc2_foundation::{NSArray, NSBundle, NSError, NSObject, NSObjectProtocol, NSString};
use objc2_user_notifications::{
    UNAuthorizationOptions, UNAuthorizationStatus, UNMutableNotificationContent, UNNotification,
    UNNotificationPresentationOptions, UNNotificationRequest, UNNotificationResponse,
    UNNotificationSettings, UNNotificationSound, UNPushNotificationTrigger, UNUserNotificationCenter, UNUserNotificationCenterDelegate,
};
use std::ptr::NonNull;
use std::time::Duration;
use tauri::{AppHandle, Emitter, Manager};

struct Ivars {
    app: AppHandle,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements, and the class implements no Drop.
    #[unsafe(super(NSObject))]
    #[name = "GDNotificationDelegate"]
    #[ivars = Ivars]
    struct Delegate;

    unsafe impl NSObjectProtocol for Delegate {}

    unsafe impl UNUserNotificationCenterDelegate for Delegate {
        // One from the page is always wanted. One from Apple is not while the window is in front: the bell
        // shows it there.
        #[unsafe(method(userNotificationCenter:willPresentNotification:withCompletionHandler:))]
        fn will_present(
            &self,
            _center: &UNUserNotificationCenter,
            notification: &UNNotification,
            done: &block2::DynBlock<dyn Fn(UNNotificationPresentationOptions)>,
        ) {
            let in_front = || self.ivars().app.get_webview_window("main").is_some_and(|main| main.is_focused().unwrap_or(false));
            if from_apple(notification) && in_front() {
                return done.call((UNNotificationPresentationOptions::empty(),));
            }
            done.call((UNNotificationPresentationOptions::Banner
                | UNNotificationPresentationOptions::List
                | UNNotificationPresentationOptions::Sound,));
        }

        // Clicked: bring the window forward (it may be closed to the Dock) and tell the page which one.
        #[unsafe(method(userNotificationCenter:didReceiveNotificationResponse:withCompletionHandler:))]
        fn did_receive(
            &self,
            _center: &UNUserNotificationCenter,
            response: &UNNotificationResponse,
            done: &block2::DynBlock<dyn Fn()>,
        ) {
            let notification = response.notification();
            let request = notification.request();
            let app = &self.ivars().app;
            if let Some(main) = app.get_webview_window("main") {
                let _ = main.show();
                let _ = main.unminimize();
                let _ = main.set_focus();
                if !from_apple(&notification) {
                    let _ = app.emit_to("main", "gd-notification-click", request.identifier().to_string());
                }
            }
            if from_apple(&notification) {
                crate::push::clicked(app, &request.content().userInfo());
            }
            done.call(());
        }
    }
);

/// Sent by Gitterdone's server through Apple, not shown by the page.
fn from_apple(notification: &UNNotification) -> bool {
    notification.request().trigger().is_some_and(|trigger| trigger.downcast_ref::<UNPushNotificationTrigger>().is_some())
}

/// None outside an app bundle (`cargo run`), where asking for the center raises an exception.
fn center() -> Option<Retained<UNUserNotificationCenter>> {
    NSBundle::mainBundle().bundleIdentifier()?;
    Some(UNUserNotificationCenter::currentNotificationCenter())
}

/// Once, during setup: a click that launches the app is delivered only to a delegate set by then.
pub fn install(app: &AppHandle) {
    let Some(center) = center() else { return };
    let this = Delegate::alloc().set_ivars(Ivars { app: app.clone() });
    // SAFETY: NSObject's init, on an object whose ivars are set.
    let delegate: Retained<Delegate> = unsafe { msg_send![super(this), init] };
    center.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
    // The center holds its delegate weakly; this one lives as long as the app.
    std::mem::forget(delegate);
}

fn read_permission(done: impl Fn(&'static str) + 'static) {
    let Some(center) = center() else { return done("denied") };
    let block = block2::RcBlock::new(move |settings: NonNull<UNNotificationSettings>| {
        // SAFETY: the system passes a valid settings object for the length of the call.
        let status = unsafe { settings.as_ref() }.authorizationStatus();
        done(if status == UNAuthorizationStatus::NotDetermined {
            "default"
        } else if status == UNAuthorizationStatus::Denied {
            "denied"
        } else {
            "granted"
        });
    });
    center.getNotificationSettingsWithCompletionHandler(&block);
}

/// As the web names it: "granted", "denied" or "default" (never asked).
pub async fn permission() -> &'static str {
    let (tx, mut rx) = tauri::async_runtime::channel(1);
    read_permission(move |p| { let _ = tx.try_send(p); });
    rx.recv().await.unwrap_or("default")
}

/// The same, for setup, before the page's first script runs. The answer comes on another thread at once.
pub fn permission_at_launch() -> &'static str {
    let (tx, rx) = std::sync::mpsc::channel();
    read_permission(move |p| { let _ = tx.send(p); });
    rx.recv_timeout(Duration::from_millis(500)).unwrap_or("default")
}

/// Shows macOS's own prompt the first time; after that it answers at once with what was chosen.
pub async fn request() -> &'static str {
    let (tx, mut rx) = tauri::async_runtime::channel::<()>(1);
    {
        let Some(center) = center() else { return "denied" };
        let block = block2::RcBlock::new(move |_granted: Bool, _error: *mut NSError| { let _ = tx.try_send(()); });
        center.requestAuthorizationWithOptions_completionHandler(
            UNAuthorizationOptions::Alert | UNAuthorizationOptions::Sound,
            &block,
        );
    }
    let _ = rx.recv().await;
    permission().await
}

/// One with the same tag as an earlier one replaces it, as on the web.
pub async fn show(tag: String, title: String, body: String) -> Result<(), String> {
    let (tx, mut rx) = tauri::async_runtime::channel(1);
    {
        let center = center().ok_or("Notifications need the installed app.")?;
        let content = UNMutableNotificationContent::new();
        content.setTitle(&NSString::from_str(&title));
        content.setBody(&NSString::from_str(&body));
        content.setSound(Some(&UNNotificationSound::defaultSound()));
        let request = UNNotificationRequest::requestWithIdentifier_content_trigger(
            &NSString::from_str(&tag),
            &content,
            None,
        );
        let block = block2::RcBlock::new(move |error: *mut NSError| { let _ = tx.try_send(error.is_null()); });
        center.addNotificationRequest_withCompletionHandler(&request, Some(&block));
    }
    match rx.recv().await {
        Some(true) => Ok(()),
        _ => Err("The notification could not be shown.".to_string()),
    }
}

pub fn close(tag: &str) {
    let Some(center) = center() else { return };
    center.removeDeliveredNotificationsWithIdentifiers(&NSArray::from_retained_slice(&[NSString::from_str(tag)]));
}

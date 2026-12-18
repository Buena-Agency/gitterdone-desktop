//! Pure trust-boundary checks. A valid web origin is necessary but is not an
//! authentication grant: task data and mutations remain authorized by the app.
use tauri::Url;

pub const APP_ORIGIN: &str = "https://app.gitterdone.org";

/// The packaged capabilities cover this origin only. An environment variable
/// must not silently grant native bridge access to an arbitrary deployment.
pub fn trusted_app_url(value: &str) -> Result<Url, &'static str> {
    if value != APP_ORIGIN && value != "https://app.gitterdone.org/" {
        return Err("unsupported desktop application origin");
    }
    Url::parse(APP_ORIGIN).map_err(|_| "invalid application origin")
}

pub fn allow_navigation(url: &Url) -> bool {
    url.scheme() == "https"
        && url.host_str() == Some("app.gitterdone.org")
        && url.port_or_known_default() == Some(443)
        && url.username().is_empty()
        && url.password().is_none()
}

/// Opener's Rust API is privileged; never pass it an arbitrary webview scheme.
pub fn allow_external(url: &Url) -> bool {
    if url.as_str().len() > 4096
        || url.as_str().chars().any(char::is_control)
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return false;
    }
    match url.scheme() {
        "http" | "https" => url.host_str().is_some(),
        "mailto" => !url.path().is_empty(),
        _ => false,
    }
}

/// The label and URL must come from Tauri's injected WebviewWindow, never from
/// JSON arguments supplied by the invoking page.
pub fn command_allowed(label: &str, url: &Url, command: &str) -> bool {
    if !allow_navigation(url) {
        return false;
    }
    match label {
        "main" => matches!(
            command,
            "gd_focus_started"
                | "gd_app_ready"
                | "gd_log"
                | "gd_set_badge"
                | "gd_set_quick_task_shortcuts"
                | "gd_quit_and_install"
        ),
        "pill" if matches!(url.path(), "/pill" | "/pill/") => matches!(
            command,
            "gd_open_task" | "gd_resize_pill" | "gd_move_pill" | "gd_set_anim" | "gd_log"
        ),
        _ => false,
    }
}

/// How many global "Create task" shortcuts the person can have at once.
pub const QUICK_TASK_SLOTS: usize = 2;

const QUICK_TASK_NAMED_KEYS: [&str; 28] = [
    "Space", "Enter", "Tab", "Backspace", "Delete", "Insert", "Home", "End", "PageUp", "PageDown", "Up",
    "Down", "Left", "Right", "Plus", "Minus", "Period", "Comma", "Slash", "Backslash", "Semicolon",
    "Quote", "Backquote", "BracketLeft", "BracketRight", "Equal", "Escape", "CapsLock",
];

/// The accelerator when `value` is a global shortcut the shell will register, else None. It is the rule
/// the web app applies (lib/quickTaskShortcut.ts): one main key and Ctrl/Cmd or Alt, so a bare letter
/// is never taken from every other app. The page's value is untrusted input here, so it is checked again.
pub fn quick_task_accelerator(value: &str) -> Option<String> {
    if value.len() > 64 {
        return None;
    }
    let mut parts: Vec<&str> = value.split('+').map(str::trim).collect();
    let key = parts.pop()?;
    let function_key = key.starts_with('F')
        && !key[1..].starts_with('0')
        && key[1..].parse::<u8>().is_ok_and(|n| (1..=24).contains(&n));
    let single = key.len() == 1 && key.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit());
    if !(single || function_key || QUICK_TASK_NAMED_KEYS.contains(&key)) {
        return None;
    }
    let order = ["CommandOrControl", "Alt", "Shift"];
    if parts.iter().any(|m| !order.contains(m)) {
        return None;
    }
    let has = |m: &str| parts.contains(&m);
    let used = order.iter().filter(|m| has(m)).count();
    if parts.len() != used || !(has("CommandOrControl") || has("Alt")) {
        return None;
    }
    let mut out: Vec<&str> = order.iter().copied().filter(|m| has(m)).collect();
    out.push(key);
    Some(out.join("+"))
}

pub fn task_url(task_id: &str) -> Result<Url, &'static str> {
    // public.tasks.id is a UUID. Keep the navigation argument narrow even
    // though query_pairs_mut also escapes query delimiters.
    if task_id.len() != 36
        || !task_id.bytes().enumerate().all(|(index, byte)| {
            if matches!(index, 8 | 13 | 18 | 23) {
                byte == b'-'
            } else {
                byte.is_ascii_hexdigit()
            }
        })
    {
        return Err("invalid task identifier");
    }
    let mut url = trusted_app_url(APP_ORIGIN)?;
    url.query_pairs_mut().append_pair("task", task_id);
    Ok(url)
}

pub fn bounded_log_message(message: &str) -> String {
    message
        .chars()
        .take(2048)
        .map(|character| if character.is_control() { ' ' } else { character })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(value: &str) -> Url {
        Url::parse(value).unwrap()
    }

    #[test]
    fn app_config_is_canonical_root_only() {
        assert!(trusted_app_url(APP_ORIGIN).is_ok());
        assert!(trusted_app_url("https://app.gitterdone.org/").is_ok());
        for value in [
            "https://app.gitterdone.org.evil.test",
            "https://app.gitterdone.org@evil.test",
            "https://user@app.gitterdone.org",
            "https://app.gitterdone.org/pill",
            "https://app.gitterdone.org/?next=evil",
            "https://app.gitterdone.org/#fragment",
            "http://app.gitterdone.org",
            "https://app.gitterdone.org:444",
            "https://staging.gitterdone.org",
            " https://app.gitterdone.org",
        ] {
            assert!(trusted_app_url(value).is_err(), "{value}");
        }
    }

    #[test]
    fn navigation_uses_parsed_origin_not_string_prefix_or_scheme_shortcuts() {
        assert!(allow_navigation(&url("https://app.gitterdone.org/?task=abc#view")));
        assert!(allow_navigation(&url("https://app.gitterdone.org:443/pill")));
        for value in [
            "https://app.gitterdone.org.evil.test/",
            "https://app.gitterdone.org@evil.test/",
            "https://user:pass@app.gitterdone.org/",
            "http://app.gitterdone.org/",
            "https://app.gitterdone.org:444/",
            "about:blank",
            "data:text/html,hello",
            "blob:https://app.gitterdone.org/id",
            "file:///etc/passwd",
            "javascript:alert(1)",
        ] {
            assert!(!allow_navigation(&url(value)), "{value}");
        }
    }

    #[test]
    fn external_opening_has_an_explicit_scheme_and_size_allowlist() {
        for value in ["https://example.org/path", "http://example.org/", "mailto:help@example.org"] {
            assert!(allow_external(&url(value)), "{value}");
        }
        for value in ["file:///tmp/test", "javascript:alert(1)", "data:text/html,hi", "ms-settings:privacy", "mailto:", "https://user:pass@example.org/"] {
            assert!(!allow_external(&url(value)), "{value}");
        }
        assert!(!allow_external(&url(&format!("https://example.org/{}", "a".repeat(4096)))));
    }

    #[test]
    fn commands_are_bound_to_the_native_caller_and_pill_path() {
        let main = url("https://app.gitterdone.org/");
        let pill = url("https://app.gitterdone.org/pill?compact=true");
        let main_commands = [
            "gd_focus_started", "gd_app_ready", "gd_log", "gd_set_badge", "gd_set_quick_task_shortcuts",
            "gd_quit_and_install",
        ];
        let pill_commands = ["gd_open_task", "gd_resize_pill", "gd_move_pill", "gd_set_anim", "gd_log"];
        for command in main_commands.iter().chain(pill_commands.iter()) {
            assert_eq!(command_allowed("main", &main, command), main_commands.contains(command));
            assert_eq!(command_allowed("pill", &pill, command), pill_commands.contains(command));
            assert!(!command_allowed("splash", &main, command));
            assert!(!command_allowed("unknown", &main, command));
            assert!(!command_allowed("pill", &main, command));
            assert!(!command_allowed("main", &url("https://example.org/"), command));
        }
        assert!(!command_allowed("main", &main, "unknown"));
        assert!(!command_allowed("pill", &url("https://app.gitterdone.org/pill/extra"), "gd_open_task"));
        assert!(command_allowed("pill", &url("https://app.gitterdone.org/pill/"), "gd_open_task"));
    }

    #[test]
    fn quick_task_shortcuts_need_a_main_key_and_ctrl_cmd_or_alt() {
        for (value, want) in [
            ("Alt+N", "Alt+N"),
            ("Shift+CommandOrControl+Space", "CommandOrControl+Shift+Space"),
            ("CommandOrControl+F12", "CommandOrControl+F12"),
            ("Alt+Shift+5", "Alt+Shift+5"),
        ] {
            assert_eq!(quick_task_accelerator(value).as_deref(), Some(want), "{value}");
        }
        let too_long = format!("Alt+{}", "N".repeat(64));
        for value in [
            "", "N", "Shift+N", "Space", "CommandOrControl", "CommandOrControl+Nope", "Super+N", "Alt+Alt+N",
            "Alt+n", "Alt+F0", "Alt+F25", "Alt+F01", "Alt+N+M", "Alt++", too_long.as_str(),
        ] {
            assert_eq!(quick_task_accelerator(value), None, "{value}");
        }
    }

    #[test]
    fn task_link_cannot_inject_query_path_or_origin() {
        let id = "12345678-1234-1234-abcd-123456789abc";
        assert_eq!(task_url(id).unwrap().as_str(), format!("{APP_ORIGIN}/?task={id}"));
        for value in ["", "abc", "../../task", "id&admin=true", "12345678-1234-1234-abcd-123456789abg", "https://evil.test/"] {
            assert!(task_url(value).is_err(), "{value}");
        }
    }

    #[test]
    fn logs_are_single_line_and_utf8_safe_bounded() {
        assert_eq!(bounded_log_message("ok\nforged\r\t\0line"), "ok forged   line");
        let message = bounded_log_message(&"🦀".repeat(3000));
        assert_eq!(message.chars().count(), 2048);
        assert!(message.len() <= 8192);
    }
}

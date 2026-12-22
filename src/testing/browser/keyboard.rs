//! The names of the keys that a browser test may press.

use super::driver::Failure;

const MODIFIERS: [&str; 15] = [
    "alt",
    "altleft",
    "altright",
    "cmd",
    "command",
    "control",
    "controlleft",
    "controlright",
    "ctrl",
    "meta",
    "metaleft",
    "metaright",
    "shift",
    "shiftleft",
    "shiftright",
];

const KEYS: [&str; 20] = [
    "arrowdown",
    "arrowleft",
    "arrowright",
    "arrowup",
    "backspace",
    "delete",
    "down",
    "end",
    "enter",
    "esc",
    "escape",
    "home",
    "left",
    "pagedown",
    "pageup",
    "return",
    "right",
    "space",
    "tab",
    "up",
];

// `agent-browser` passes these on to the page as they're written, so their case matters...
const EXACT_KEYS: [&str; 7] = [
    "CapsLock",
    "ContextMenu",
    "Insert",
    "NumLock",
    "Pause",
    "PrintScreen",
    "ScrollLock",
];

/// The key or chord that `agent-browser` presses for `key`, such as `Control+a`.
///
/// `agent-browser` ignores a name it doesn't know, so an unknown one fails here.
pub(super) fn chord(key: &str) -> Result<String, Failure> {
    let mut chord = String::new();
    let mut rest = key;

    while let Some((modifier, after)) = rest.split_once('+')
        && !after.is_empty()
    {
        if modifier == "ControlOrMeta" {
            chord.push_str(if cfg!(target_os = "macos") { "Meta" } else { "Control" });
        } else if MODIFIERS.contains(&modifier.to_ascii_lowercase().as_str()) {
            chord.push_str(modifier);
        } else {
            return Err(unknown(key));
        }

        chord.push('+');
        rest = after;
    }

    // A character outside ASCII is typed, which can't be combined with a modifier...
    let is_character = rest.chars().count() == 1 && (rest.is_ascii() || chord.is_empty());
    if !is_character && !is_named(rest) {
        return Err(unknown(key));
    }

    Ok(chord + rest)
}

fn is_named(key: &str) -> bool {
    let name = key.to_ascii_lowercase();
    let is_code = |prefix: &str, is_valid: fn(&u8) -> bool| {
        name.strip_prefix(prefix)
            .is_some_and(|code| code.len() == 1 && code.as_bytes().iter().all(is_valid))
    };
    let is_function = || {
        key.strip_prefix('F')
            .filter(|number| !number.starts_with(['0', '+']))
            .and_then(|number| number.parse::<u8>().ok())
            .is_some_and(|number| (1..=24).contains(&number))
    };

    KEYS.contains(&name.as_str())
        || MODIFIERS.contains(&name.as_str())
        || EXACT_KEYS.contains(&key)
        || is_code("key", u8::is_ascii_lowercase)
        || is_code("digit", u8::is_ascii_digit)
        || is_function()
}

fn unknown(key: &str) -> Failure {
    format!(
        "`{key}` isn't a key. Use a character, a name such as `Enter` or `ArrowDown`, or a chord such as `Control+a`, and type text with `fill` or `type_in_slowly`"
    )
}

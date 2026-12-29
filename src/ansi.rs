use regex::Regex;
use std::sync::LazyLock;

static ANSI: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\x1b\[[0-9;?]*[A-Za-z]|\x1b\][^\x07]*(?:\x07|\x1b\\)|\x1b[()][0-9A-Za-z]|[\x00-\x08\x0b\x0c\x0e-\x1f]").unwrap()
});

/// `waitFor` and the port scanner both read output with the escapes taken out. Vite prints
/// its port in colour, so the raw stream reads `localhost:\x1b[36m2079` and matches nothing.
pub fn strip_ansi(text: &str) -> std::borrow::Cow<'_, str> {
    ANSI.replace_all(text, "")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_colour_osc_and_control() {
        assert_eq!(strip_ansi("localhost:\x1b[36m2079\x1b[39m"), "localhost:2079");
        assert_eq!(strip_ansi("\x1b]0;title\x07ready"), "ready");
        assert_eq!(strip_ansi("a\x08b\r\nc"), "ab\r\nc");
        assert_eq!(strip_ansi("\x1b(Bplain"), "plain");
    }
}

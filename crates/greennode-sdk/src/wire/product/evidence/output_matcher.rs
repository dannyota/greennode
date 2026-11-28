use super::{Evidence, peer, response};
use response::Screen;

pub(crate) struct OutputMatcher<'a> {
    pub(super) matcher: response::BodyMatcher<'a>,
}

impl OutputMatcher<'_> {
    pub(crate) fn text(&self, text: &str) -> Screen {
        self.matcher.scan(text.as_bytes(), false)
    }

    pub(crate) fn number(&self, text: &str) -> Screen {
        let raw = self.text(text);
        if !raw.is_clean() {
            return raw;
        }
        let Ok(value) = text.parse::<f64>() else {
            return Screen::Indeterminate;
        };
        peer::rendered_number_reflects(&self.matcher, value, false)
    }
}

impl std::fmt::Debug for Evidence {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Evidence([redacted])")
    }
}

impl Evidence {
    pub(crate) fn output_matcher(&self, size: usize) -> OutputMatcher<'_> {
        OutputMatcher {
            matcher: response::BodyMatcher::for_output(self.credentials(), size),
        }
    }
}

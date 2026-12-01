use super::{Error, Failure, SafeText};

/// A reconciliation step for a write that may have left a resource to inspect.
#[derive(Clone, Copy, Eq, PartialEq)]
#[non_exhaustive]
pub enum RecoveryAction {
    /// Check for a volume with the requested name before placing another order.
    /// CreateVolume attaches this action to uncertain dispatch, unusable acknowledgements,
    /// and confirmation failures when the separate no-repeat action does not apply.
    CheckExistingVolume,
    /// Keep the acknowledged volume. CreateVolume attaches this action when its settlement bound expires.
    DoNotRepeatVolumeCreate,
}

crate::error::debug_record!(RecoveryAction; CheckExistingVolume, DoNotRepeatVolumeCreate);

impl RecoveryAction {
    fn messages(self) -> [Option<&'static str>; 2] {
        match self {
            Self::CheckExistingVolume => [
                Some("Check for an existing volume with the exact name before retrying."),
                None,
            ],
            Self::DoNotRepeatVolumeCreate => [
                Some("The volume exists and this create must not be repeated."),
                Some("Creation was accepted. Do not retry."),
            ],
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct RecoveryGuidance {
    action: RecoveryAction,
    messages: [Option<&'static str>; 2],
}

impl crate::error::DetailValue for RecoveryGuidance {}

impl RecoveryGuidance {
    fn screen(&mut self, reflects: &impl Fn(&str) -> bool) {
        for message in &mut self.messages {
            *message = message.filter(|text| !reflects(text));
        }
    }
}

impl Error {
    /// Returns the reconciliation step even if its diagnostic text was withheld.
    pub fn recovery_action(&self) -> Option<RecoveryAction> {
        self.internal_detail::<RecoveryGuidance>()
            .map(|guidance| guidance.action)
    }

    /// Returns `None` when no recovery action is attached. `Some("")` means
    /// the action is available through [`Error::recovery_action`] and its fixed text was withheld.
    pub fn recovery_diagnostic(&self) -> Option<&'static str> {
        self.internal_detail::<RecoveryGuidance>().map(|guidance| {
            guidance
                .messages
                .into_iter()
                .flatten()
                .next()
                .unwrap_or_default()
        })
    }

    pub(crate) fn with_recovery_action(
        self,
        action: RecoveryAction,
        reflects: impl Fn(&str) -> bool,
    ) -> Self {
        let mut guidance = RecoveryGuidance {
            action,
            messages: action.messages(),
        };
        guidance.screen(&reflects);
        self.with_outer_detail(guidance)
    }

    pub(super) fn screen_recovery(&mut self, reflects: &impl Fn(&str) -> bool) {
        if let Some(guidance) = self
            .detail
            .as_mut()
            .and_then(|detail| detail.value_mut().downcast_mut::<RecoveryGuidance>())
        {
            guidance.screen(reflects);
        }
    }
}

impl<T> Failure<T> {
    /// Returns the reconciliation step attached to this failure's error.
    /// A write can have reached the service without carrying a recovery action.
    pub fn recovery_action(&self) -> Option<RecoveryAction> {
        self.error().recovery_action()
    }
}

/// Safe recovery guidance for a write failure.
pub struct RecoveryAdvice(pub(super) SafeText);

crate::error::debug_record!(RecoveryAdvice(0));

impl RecoveryAdvice {
    pub(crate) fn new(message: &str) -> Self {
        Self(SafeText::new(message, &[]))
    }

    pub(crate) fn screened(candidates: &[&str], reflects: impl Fn(&str) -> bool) -> Option<Self> {
        candidates.iter().find_map(|message| {
            let advice = Self::new(message);
            (!message.is_empty() && advice.message() == *message && !reflects(message))
                .then_some(advice)
        })
    }

    pub(crate) fn screened_with_cause(
        candidates: &[&str],
        cause: &str,
        reflects: impl Fn(&str) -> bool,
    ) -> Option<Self> {
        let cause = Self::screened(&[cause], &reflects)?;
        candidates.iter().find_map(|line| {
            let line = Self::screened(&[line], &reflects)?;
            let joined = format!("{}\n{}", line.message(), cause.message());
            (joined.len() <= SafeText::LIMIT && !reflects(&joined))
                .then_some(Self(SafeText(joined)))
        })
    }

    pub(crate) fn with_details(
        prefix: &str,
        details: impl IntoIterator<Item = SafeText>,
        advice: &str,
        reflects: impl Fn(&str) -> bool,
    ) -> Self {
        let fallback = format!("{prefix}; {advice}");
        let mut message = prefix.to_owned();
        for detail in details {
            let text = detail.as_str();
            let separator = if message.len() == prefix.len() {
                "; "
            } else {
                "\n"
            };
            let remaining =
                SafeText::LIMIT.saturating_sub(message.len() + separator.len() + 2 + advice.len());
            let text = &text[..text.floor_char_boundary(remaining)];
            if !text.is_empty() {
                message.push_str(separator);
                message.push_str(text);
            }
        }
        message.push_str("; ");
        message.push_str(advice);
        if message.len() <= SafeText::LIMIT && !reflects(&message) {
            Self(SafeText(message))
        } else if fallback.len() <= SafeText::LIMIT && !reflects(&fallback) {
            Self(SafeText(fallback))
        } else {
            Self::new("")
        }
    }

    /// Returns the recovery guidance, which can include a sanitized service reason.
    pub fn message(&self) -> &str {
        self.0.as_str()
    }
}

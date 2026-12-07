use super::{Diagnostic, HttpStatus, RecoveryAdvice, SystemTagText};
use std::{any::Any, fmt::Debug};
use zeroize::Zeroizing;

type Value = dyn Any + Send + Sync;

pub(crate) trait DetailValue: Any + Send + Sync + Debug {
    fn covers_declared_status(&self, _status: Option<u16>) -> bool {
        false
    }
}

impl DetailValue for String {}

impl DetailValue for &'static str {}

impl DetailValue for http::StatusCode {}

impl DetailValue for u32 {}

impl DetailValue for usize {}

trait Erased: Debug + Send + Sync {
    fn value(&self) -> &Value;
    fn value_mut(&mut self) -> &mut Value;
    fn covers_declared_status(&self, status: Option<u16>) -> bool;
}

impl<T: DetailValue> Erased for T {
    fn value(&self) -> &Value {
        self
    }

    fn value_mut(&mut self) -> &mut Value {
        self
    }

    fn covers_declared_status(&self, status: Option<u16>) -> bool {
        DetailValue::covers_declared_status(self, status)
    }
}

pub(super) struct Detail {
    value: Box<dyn Erased>,
    withheld: bool,
    private: bool,
    receipt: bool,
}

impl Detail {
    pub(super) fn new(value: impl DetailValue) -> Self {
        let value: Box<dyn Erased> = match (&value as &dyn Any).downcast_ref::<http::StatusCode>() {
            Some(status) => Box::new(HttpStatus(*status)),
            None => Box::new(value),
        };
        Self {
            value,
            withheld: false,
            private: false,
            receipt: false,
        }
    }

    pub(super) fn mark_private(&mut self) {
        self.private = true;
    }

    pub(super) fn mark_receipt(&mut self) {
        self.receipt = true;
    }

    pub(super) fn is_receipt(&self) -> bool {
        self.receipt
    }

    pub(super) fn covers_declared_status(&self, status: Option<u16>) -> bool {
        self.receipt && self.value.covers_declared_status(status)
    }

    pub(super) fn is_private(&self) -> bool {
        self.private
    }

    pub(super) fn value(&self) -> &Value {
        self.value.as_ref().value()
    }

    pub(super) fn value_mut(&mut self) -> &mut Value {
        self.value.as_mut().value_mut()
    }

    pub(super) fn public<T: Any>(&self) -> Option<&T> {
        (!self.withheld && !self.private)
            .then(|| self.value().downcast_ref())
            .flatten()
    }

    pub(super) fn screen_fields(&mut self, reflects: &impl Fn(&str) -> bool) {
        let value = self.value.as_mut().value_mut();
        if let Some(text) = value.downcast_mut::<&'static str>()
            && reflects(text)
        {
            *text = "";
        }
        if let Some(text) = value.downcast_mut::<String>()
            && reflects(text)
        {
            text.clear();
        }
        if let Some(advice) = value.downcast_mut::<RecoveryAdvice>()
            && reflects(advice.message())
        {
            advice.0.0.clear();
        }
        if let Some(text) = value.downcast_mut::<SystemTagText>()
            && reflects(text.message())
        {
            text.0.clear();
        }
        self.withheld |= value
            .downcast_ref::<Diagnostic>()
            .is_some_and(|value| reflects(value.message()))
            || value
                .downcast_ref::<HttpStatus>()
                .is_some_and(|value| reflects(value.0.as_str()));
    }

    pub(super) fn screen_public(&mut self, reflects: &impl Fn(&str) -> bool) {
        let value = self.value.as_mut().value_mut();
        if let Some(arithmetic) = value.downcast_mut::<crate::pricing::EstimateArithmeticError>() {
            if reflects(arithmetic.stage) {
                arithmetic.stage = "";
            }
            if reflects(&arithmetic.item_key) {
                arithmetic.item_key = "<redacted>".into();
            }
            self.withheld |= reflects(arithmetic.stage) || reflects(&arithmetic.item_key);
        }
        self.withheld |= debug_reflects(self.value.as_ref(), reflects);
    }
}

pub(crate) fn debug_reflects(
    value: &(impl Debug + ?Sized),
    reflects: &impl Fn(&str) -> bool,
) -> bool {
    [false, true]
        .into_iter()
        .any(|alternate| render_debug(value, alternate).is_none_or(|text| reflects(&text)))
}

type RenderMeter = Box<dyn Fn(usize) -> bool>;

thread_local! {
    static RENDER_METER: std::cell::RefCell<Option<RenderMeter>> = const { std::cell::RefCell::new(None) };
}

struct RestoreMeter(Option<RenderMeter>);

impl Drop for RestoreMeter {
    fn drop(&mut self) {
        RENDER_METER.with(|slot| *slot.borrow_mut() = self.0.take());
    }
}

impl super::Error {
    pub(crate) fn with_render_meter<T>(
        meter: impl Fn(usize) -> bool + 'static,
        render: impl FnOnce() -> T,
    ) -> T {
        let previous = RENDER_METER.with(|slot| slot.borrow_mut().replace(Box::new(meter)));
        let _restore = RestoreMeter(previous);
        render()
    }
}

fn render_work(len: usize) -> bool {
    RENDER_METER.with(|slot| slot.borrow().as_ref().is_none_or(|meter| meter(len)))
}

pub(crate) fn write_debug(
    formatter: &mut std::fmt::Formatter<'_>,
    fields: impl Fn(&mut std::fmt::Formatter<'_>) -> std::fmt::Result,
) -> std::fmt::Result {
    if !render_work(0) {
        return Err(std::fmt::Error);
    }
    struct Neutral<F>(F);
    impl<F: Fn(&mut std::fmt::Formatter<'_>) -> std::fmt::Result> Debug for Neutral<F> {
        fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            (self.0)(formatter)
        }
    }
    if formatter.alternate() {
        write!(formatter, "{:#?}", Neutral(fields))
    } else {
        write!(formatter, "{:?}", Neutral(fields))
    }
}

fn render_debug(value: &(impl Debug + ?Sized), alternate: bool) -> Option<Zeroizing<String>> {
    use std::fmt::{self, Write};
    struct Buffer(Zeroizing<String>);
    impl Write for Buffer {
        fn write_str(&mut self, text: &str) -> fmt::Result {
            if self.0.len().saturating_add(text.len()) > 64 << 20 || !render_work(text.len()) {
                return Err(fmt::Error);
            }
            self.0.push_str(text);
            Ok(())
        }
    }
    let mut buffer = Buffer(Zeroizing::new(String::new()));
    if alternate {
        write!(buffer, "{value:#?}").ok()?;
    } else {
        write!(buffer, "{value:?}").ok()?;
    }
    Some(buffer.0)
}

macro_rules! debug_record {
    ($name:ident $(<$item:ident>)? { $($field:ident),* $(,)? }) => {
        impl $(<$item: crate::error::DetailValue>)? crate::error::DetailValue for $name $(<$item>)? {}
        impl $(<$item: std::fmt::Debug>)? std::fmt::Debug for $name $(<$item>)? {
            fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                crate::error::write_debug(formatter, |f| {
                    let Self { $($field,)* } = self;
                    f.debug_struct(stringify!($name))
                        $(.field(stringify!($field).trim_start_matches("r#"), $field))*
                        .finish()
                })
            }
        }
    };
    ($name:ident; $($variant:ident),* $(,)?) => {
        impl crate::error::DetailValue for $name {}
        impl std::fmt::Debug for $name {
            fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str(match self { $(Self::$variant => stringify!($variant),)* })
            }
        }
    };
    ($name:ident<$item:ident>; $value:ident, $empty:ident) => {
        impl<$item: crate::error::DetailValue> crate::error::DetailValue for $name<$item> {}
        impl<$item: std::fmt::Debug> std::fmt::Debug for $name<$item> {
            fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                crate::error::write_debug(formatter, |f| match self {
                    Self::$value(value) => f.debug_tuple(stringify!($value)).field(value).finish(),
                    Self::$empty => f.write_str(stringify!($empty)),
                })
            }
        }
    };
    ($name:ident [ $($variant:ident { $($field:ident),* }),* $(,)? ]) => {
        impl crate::error::DetailValue for $name {}
        impl std::fmt::Debug for $name {
            fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                crate::error::write_debug(formatter, |f| match self {
                    $(Self::$variant { $($field),* } => f.debug_struct(stringify!($variant))
                        $(.field(stringify!($field), $field))*
                        .finish(),)*
                })
            }
        }
    };
    ($name:ident $(<$item:ident>)? => |$value:ident, $formatter:ident| $body:block) => {
        impl $(<$item: crate::error::DetailValue>)? crate::error::DetailValue for $name $(<$item>)? {}
        impl $(<$item>)? std::fmt::Debug for $name $(<$item>)? {
            fn fmt(&$value, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                crate::error::write_debug(formatter, |$formatter| $body)
            }
        }
    };
    ($name:ident unit) => {
        impl crate::error::DetailValue for $name {}
        crate::error::debug_record!($name unit without_detail);
    };
    ($name:ident unit without_detail) => {
        impl std::fmt::Debug for $name {
            fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str(stringify!($name))
            }
        }
    };
    ($name:ident ($field:tt)) => {
        impl crate::error::DetailValue for $name {}
        impl std::fmt::Debug for $name {
            fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                crate::error::write_debug(formatter, |f| {
                    f.debug_tuple(stringify!($name)).field(&self.$field).finish()
                })
            }
        }
    };
}

pub(crate) use debug_record;

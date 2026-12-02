use http::{Method, StatusCode};

use crate::wire::product::redirect::Retry;

#[derive(Clone, Copy)]
pub(in crate::network::vpc::writes) struct Request {
    pub(in crate::network::vpc::writes) id: &'static str,
    pub(in crate::network::vpc::writes) template: &'static str,
    pub(in crate::network::vpc::writes) method: &'static Method,
    pub(in crate::network::vpc::writes) success: &'static [StatusCode],
    pub(in crate::network::vpc::writes) retry: Retry,
    pub(in crate::network::vpc::writes) withheld: Option<&'static str>,
    pub(in crate::network::vpc::writes) checks_inventory_on_server_error: bool,
}

impl Request {
    pub(in crate::network::vpc::writes) const fn new(
        id: &'static str,
        template: &'static str,
        method: &'static Method,
        success: &'static [StatusCode],
    ) -> Self {
        Self {
            id,
            template,
            method,
            success,
            retry: Retry::NonIdempotent,
            withheld: None,
            checks_inventory_on_server_error: false,
        }
    }

    pub(in crate::network::vpc::writes) const fn once(mut self) -> Self {
        self.retry = Retry::Once;
        self
    }

    pub(in crate::network::vpc::writes) const fn repeatable(mut self) -> Self {
        self.retry = Retry::Repeatable;
        self
    }

    pub(in crate::network::vpc::writes) const fn withheld(mut self, message: &'static str) -> Self {
        self.withheld = Some(message);
        self
    }
    pub(in crate::network::vpc::writes) const fn checks_inventory_on_server_error(
        mut self,
    ) -> Self {
        self.checks_inventory_on_server_error = true;
        self
    }
}

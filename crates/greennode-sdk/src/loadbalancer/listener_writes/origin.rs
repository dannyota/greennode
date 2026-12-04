use super::{CreateListenerInput, UpdateListenerInput};
use crate::config::session::Session;

pub(super) trait ListenerOrigin {
    fn record(&self, session: &Session);
}

pub(super) fn record_origin_input<T: ListenerOrigin>(session: &Session, input: &T) {
    input.record(session);
}

impl ListenerOrigin for CreateListenerInput {
    fn record(&self, session: &Session) {
        let input = self;
        let default = CreateListenerInput::default();
        session.record_origin_input(
            &(
                (
                    &input.load_balancer_id,
                    &input.name,
                    &input.protocol,
                    &input.port,
                    &input.default_pool_id,
                    &input.timeout_client,
                    &input.timeout_member,
                    &input.timeout_connection,
                    &input.allowed_cidrs,
                    &input.certificate_ids,
                    &input.default_certificate_id,
                    &input.client_certificate_id,
                    &input.no_wait,
                ),
                input
                    .insert_headers
                    .iter()
                    .map(|header| header.header_name.clone())
                    .collect::<Vec<_>>(),
            ),
            Some(&(
                (
                    &default.load_balancer_id,
                    &default.name,
                    &default.protocol,
                    &default.port,
                    &default.default_pool_id,
                    &default.timeout_client,
                    &default.timeout_member,
                    &default.timeout_connection,
                    &default.allowed_cidrs,
                    &default.certificate_ids,
                    &default.default_certificate_id,
                    &default.client_certificate_id,
                    &default.no_wait,
                ),
                Vec::<String>::new(),
            )),
        );
    }
}

impl ListenerOrigin for UpdateListenerInput {
    fn record(&self, session: &Session) {
        let input = self;
        let default = UpdateListenerInput::default();
        session.record_origin_input(
            &(
                (
                    &input.load_balancer_id,
                    &input.listener_id,
                    &input.default_pool_id,
                    &input.timeout_client,
                    &input.timeout_member,
                    &input.timeout_connection,
                    &input.allowed_cidrs,
                    &input.certificate_ids,
                    &input.default_certificate_id,
                    &input.client_certificate_id,
                    &input.no_wait,
                ),
                input.insert_headers.as_ref().map(|headers| {
                    headers
                        .iter()
                        .map(|header| header.header_name.clone())
                        .collect::<Vec<_>>()
                }),
            ),
            Some(&(
                (
                    &default.load_balancer_id,
                    &default.listener_id,
                    &default.default_pool_id,
                    &default.timeout_client,
                    &default.timeout_member,
                    &default.timeout_connection,
                    &default.allowed_cidrs,
                    &default.certificate_ids,
                    &default.default_certificate_id,
                    &default.client_certificate_id,
                    &default.no_wait,
                ),
                None::<Vec<String>>,
            )),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn listener_origin_includes_header_name_without_header_value() {
        let config = crate::Config::new(
            crate::ConfigOptions::default()
                .with_region("test-region".into())
                .with_static_token(crate::Secret::new("toy-token")),
        )
        .unwrap();
        let secret = "toy-header-secret";
        let input = CreateListenerInput {
            insert_headers: vec![crate::loadbalancer::ListenerInsertHeader {
                header_name: "X-Example".into(),
                header_value: secret.into(),
            }],
            ..Default::default()
        };
        crate::testing::flow_check_composite_scope("listener origins", &[], None, async {
            record_origin_input(config.session(), &input);
            assert!(crate::testing::flow_origin_contains("X-Example"));
            assert!(!crate::testing::flow_origin_contains(secret));
        })
        .await;
    }
}

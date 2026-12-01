use super::*;
use crate::wire::product::absence::AbsenceRoute;

#[tokio::test]
async fn a_body_free_absence_witness_decides_nothing() {
    let server = Server::start(vec![response("404 Not Found", b"{}")]);
    exit::scope(async {
        let mut evidence = Evidence::new();
        let op = declaration();
        let reply = raw_receipt(&server, &mut evidence, &op).await.unwrap();
        let classified = *reply
            .classify(op.id, op.success, (true, false, op.retry), false)
            .unwrap_err();
        let witness = evidence.screen_public_error(classified);
        assert!(absence::confirms_absence(
            &witness,
            op.id,
            "GET",
            op.template
        ));
        assert!(
            !evidence
                .use_absence(
                    &witness,
                    AbsenceRoute::global(op.id, "GET", op.template),
                    &["first"]
                )
                .unwrap()
        );
        assert_eq!(evidence.guard_checkpoint(), 0);
    })
    .await;
    assert_eq!(server.requests(), 1);
}

#[tokio::test]
async fn an_absence_receipt_decides_only_the_target_it_answered() {
    for reflection in [Reflection::Refuse, Reflection::Guard] {
        let server = Server::start(vec![response("404 Not Found", b"{}")]);
        exit::scope(async {
            let mut evidence = Evidence::new();
            let mut op = declaration();
            op.reflection = reflection;
            let reply = raw_receipt(&server, &mut evidence, &op).await.unwrap();
            let error = *reply
                .classify(op.id, op.success, (true, false, op.retry), false)
                .unwrap_err();
            drop(reply);
            let before = evidence.guard_checkpoint();
            assert!(
                !evidence
                    .use_absence(
                        &error,
                        AbsenceRoute::global(op.id, "GET", op.template),
                        &["second"]
                    )
                    .unwrap()
            );
            assert_eq!(evidence.guard_checkpoint(), before);
            assert!(
                evidence
                    .use_absence(
                        &error,
                        AbsenceRoute::global(op.id, "GET", op.template),
                        &["first"]
                    )
                    .unwrap()
            );
            assert_eq!(evidence.guard_checkpoint(), before + 1);
        })
        .await;
        assert_eq!(server.requests(), 1);
    }
}

async fn record_404_error(
    server: &Server,
    evidence: &mut Evidence,
    template: &'static str,
) -> crate::Error {
    let mut op = declaration();
    op.template = template;
    let reply = raw_receipt_at(
        server,
        evidence,
        &op,
        &Options::DEFAULT,
        &["zone-a", "record-1"],
    )
    .await
    .unwrap();
    *reply
        .classify(op.id, op.success, (true, false, op.retry), false)
        .unwrap_err()
}

#[tokio::test]
async fn an_absence_decision_needs_every_resource_id_of_its_route() {
    let server = Server::start(vec![
        response("404 Not Found", b"{}"),
        response("404 Not Found", b"{}"),
    ]);
    exit::scope(async {
        let mut evidence = Evidence::new();
        let records = "zones/{}/records/{}";
        let error = record_404_error(&server, &mut evidence, records).await;
        let target = AbsenceRoute::global("test.get", "GET", records);
        assert!(
            !evidence
                .use_absence(&error, target, &["zone-b", "record-1"])
                .unwrap()
        );
        assert!(
            evidence
                .use_absence(&error, target, &["zone-a", "record-1"])
                .unwrap()
        );
        let error = record_404_error(&server, &mut evidence, records).await;
        let before = evidence.guard_checkpoint();
        let unverified = AbsenceRoute::in_project("test.get", "GET", records);
        assert!(
            !evidence
                .use_absence(&error, unverified, &["record-1"])
                .unwrap()
        );
        assert_eq!(evidence.guard_checkpoint(), before);
    })
    .await;
    assert_eq!(server.requests(), 2);
}

async fn partial_record_list(ids: &[&str]) -> bool {
    let server = Server::start(vec![response("404 Not Found", b"{}")]);
    exit::scope(async {
        let mut evidence = Evidence::new();
        let records = "zones/{}/records/{}";
        let error = record_404_error(&server, &mut evidence, records).await;
        let target = AbsenceRoute::global("test.get", "GET", records);
        let decided = evidence.use_absence(&error, target, ids).unwrap();
        decided || evidence.guard_checkpoint() != 0
    })
    .await
}

#[tokio::test]
#[cfg_attr(
    debug_assertions,
    should_panic(expected = "needs all its resource IDs")
)]
async fn a_partial_resource_id_list_cannot_be_passed() {
    assert!(!partial_record_list(&["record-1"]).await);
}

#[tokio::test]
#[cfg_attr(
    debug_assertions,
    should_panic(expected = "needs all its resource IDs")
)]
async fn an_empty_resource_id_list_cannot_be_passed() {
    assert!(!partial_record_list(&[]).await);
}

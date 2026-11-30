use super::*;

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
                .use_absence(&witness, op.id, "GET", op.template, &["first"])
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
            for other in [&["second"][..], &["first", "second"]] {
                assert!(
                    !evidence
                        .use_absence(&error, op.id, "GET", op.template, other)
                        .unwrap()
                );
                assert_eq!(evidence.guard_checkpoint(), before);
            }
            assert!(
                evidence
                    .use_absence(&error, op.id, "GET", op.template, &["first"])
                    .unwrap()
            );
            assert_eq!(evidence.guard_checkpoint(), before + 1);
        })
        .await;
        assert_eq!(server.requests(), 1);
    }
}

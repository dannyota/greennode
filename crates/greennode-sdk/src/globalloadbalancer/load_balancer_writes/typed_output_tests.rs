use super::*;

    #[tokio::test]
    async fn exit_withholds_the_typed_deleted_flag_hidden_by_serde() {
        let failure = crate::wire::product::exit::finish!("", async {
            let mut evidence = Evidence::new();
            evidence.add_secret(&crate::Secret::new("true"));
            let result = delete_output("glb-1", true, &evidence);
            Err::<DeleteLoadBalancerOutput, _>(Failure::new(
                Error::new(crate::ErrorClass::NotSettled),
                Some(result),
                crate::WriteDispatch::MayHaveBeenSent,
            ))
        })
        .unwrap_err();
        assert!(failure.partial().is_none());
    }

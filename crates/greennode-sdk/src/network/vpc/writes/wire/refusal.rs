use super::*;

pub(super) fn vpc_refusal(
    reply: &Response,
    evidence: &Evidence,
) -> Option<Result<Error, Box<Error>>> {
    if reply.status != http::StatusCode::BAD_REQUEST {
        return None;
    }
    let receipt = reply.clean_receipt()?;
    if receipt.body().len() > 4096 || std::str::from_utf8(receipt.body()).is_err() {
        return None;
    }
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Refusal {
        message: String,
    }
    let refusal = crate::wire::product::lossy::from_slice::<Refusal>(receipt.body()).ok()?;
    if !crate::go_text::go_lower(&refusal.message).contains("contains the subnet") {
        return None;
    }
    Some((|| {
        let proof = receipt.guard_source(
            (),
            crate::wire::product::guard::ReceiptClass::Ordinary,
            evidence,
        )?;
        crate::wire::product::guard::decide_with_sources(evidence, proof.sources()?, |_| ())?;
        let error = evidence
            .screen_error(api(
                "network.DeleteVPC",
                Some(400),
                "BadRequest",
                "decision request refused",
            ))
            .with_outer_detail(crate::network::ResourceInUse);
        let message = "network: resource in use: network.DeleteVPC: decision request refused; a subnet deleted in the last 15 minutes can still block this delete, a rerun is safe";
        Ok(
            match RecoveryAdvice::screened(&[message], |text| evidence.text_reflects(text)) {
                Some(advice) => error.with_outer_detail(advice),
                None => error,
            },
        )
    })())
}

use super::super::quotes::{encoded_user_data, encrypted};
use super::*;
use std::collections::HashSet;

#[expect(
    clippy::result_large_err,
    reason = "The public API returns Failure by value"
)]
impl Client {
    pub(super) async fn refuse_server_name(
        &self,
        ctx: &RequestContext,
        name: &str,
        evidence: &mut Evidence,
        attempt_check: Option<AttemptCheck<'_>>,
    ) -> Result<SourceSet, Failure<CreateServerOutput>> {
        let ctx = self.server_deadline(ctx);
        let invalid = || {
            not_sent(invalid_input(
                "compute.CreateServer: could not confirm no server has the requested name: incomplete inventory",
            ))
        };
        let mut metadata = None;
        let mut ids = HashSet::<[u8; 32]>::new();
        let mut sources = SourceSet::default();
        for page in 1..=50 {
            let results = self
                .server_page_source::<()>(&ctx, page, 10_000, evidence, attempt_check, &sources)
                .await
                .map_err(|error| not_sent(error.into_parts().0))?;
            sources.extend(results.sources().map_err(|error| not_sent(*error))?);
            let results = results
                .into_checked(evidence)
                .map_err(|error| not_sent(*error))?;
            decide_with_sources(evidence, &sources, |_| ()).map_err(|error| not_sent(*error))?;
            let totals = (results.total_page, results.total_item, results.page_size);
            let page_count = i64::try_from(results.items.len()).map_err(|_| invalid())?;
            if results.page != page
                || results.total_page > 50
                || page_count > results.page_size
                || (results.items.is_empty()
                    && (results.total_item != 0 || page != 1 || results.total_page > 1))
                || metadata.replace(totals).is_some_and(|old| old != totals)
            {
                return Err(invalid());
            }
            for server in results.items {
                if server.name.is_empty()
                    || server.uuid.is_empty()
                    || evidence.text_reflects(&server.name)
                    || evidence.text_reflects(&server.uuid)
                    || !ids.insert(Sha256::digest(server.uuid.as_bytes()).into())
                {
                    return Err(invalid());
                }
                if server.name == name {
                    return Err(not_sent(invalid_input(
                        "compute.CreateServer: a server with the requested name already exists",
                    )));
                }
            }
            let count = i64::try_from(ids.len()).map_err(|_| invalid())?;
            if count > results.total_item || (results.total_page == 0 && count != 0) {
                return Err(invalid());
            }
            if page >= results.total_page {
                return if count == results.total_item {
                    Ok(sources)
                } else {
                    Err(invalid())
                };
            }
        }
        Err(invalid())
    }
}

pub(super) fn create_body(input: &CreateServerInput) -> Result<Value, Box<Error>> {
    let invalid = |message: &str| Box::new(invalid_input(&format!("{}: {message}", CREATE.id)));
    if input.allow_open_login && !input.attach_floating_ip {
        return Err(invalid("AllowOpenLogin requires AttachFloatingIP"));
    }
    let data = input
        .user_data
        .as_ref()
        .filter(|data| !data.expose_secret().is_empty());
    match (input.ssh_key_id.is_empty(), data.is_some()) {
        (true, false) => {
            return Err(invalid(
                "login is required: an SSH key, or user data that installs keys",
            ));
        }
        (false, true) => {
            return Err(invalid(
                "GreenNode refuses user data together with an SSH key; put the key in the cloud-config",
            ));
        }
        _ => {}
    }
    let mut value = json!({
        "name": input.name, "zoneId": input.zone_id, "flavorId": input.flavor_id,
        "imageId": input.image_id, "networkId": input.vpc_id, "subnetId": input.subnet_id,
        "securityGroup": input.security_group_ids, "rootDiskSize": input.root_disk_size,
        "rootDiskTypeId": input.root_disk_type_id, "encryptionVolume": encrypted(input),
        "isEnableAutoRenew": input.auto_renew, "attachFloating": input.attach_floating_ip,
    });
    for (key, text) in [
        ("sshKeyId", &input.ssh_key_id),
        ("dataDiskName", &input.data_disk_name),
        ("dataDiskTypeId", &input.data_disk_type_id),
        (
            "rootDiskEncryptionType",
            &input.root_disk_encryption_type_id,
        ),
        (
            "dataDiskEncryptionType",
            &input.data_disk_encryption_type_id,
        ),
        ("serverGroupId", &input.server_group_id),
    ] {
        if !text.is_empty() {
            value[key] = json!(text);
        }
    }
    if input.data_disk_size != 0 {
        value["dataDiskSize"] = json!(input.data_disk_size);
    }
    if let Some(data) = data {
        value["userData"] = json!(encoded_user_data(data).expose_secret());
        value["userDataBase64Encoded"] = json!(true);
    }
    Ok(value)
}

pub(super) fn create_error(
    failed: Failure<CreateServerOutput>,
    sensitive: bool,
    evidence: &Evidence,
) -> Failure<CreateServerOutput> {
    let (error, _, dispatch) = failed.into_parts();
    let remote_status = status(&error);
    let error = if remote_status == Some(400)
        || (sensitive && remote_status.is_some_and(|status| (400..600).contains(&status)))
    {
        let observed = error.api_error();
        let code = observed.map_or("", ApiError::code);
        let message = if sensitive {
            USER_DATA_WITHHELD
        } else {
            observed.map_or("Bad Request", ApiError::message)
        };
        let message = if remote_status == Some(400) {
            let end = message.floor_char_boundary(512 - DISK_ADVICE.len() - 2);
            format!("{}; {DISK_ADVICE}", &message[..end])
        } else {
            message.to_owned()
        };
        evidence.screen_error(
            Error::from_api(ApiError::new(
                CREATE.id,
                remote_status,
                SafeText::new(code, &[]),
                SafeText::new(&message, &[]),
                observed.is_some_and(ApiError::retryable),
            ))
            .retaining_response_proof(&error)
            .unwrap_or_else(|_| error.into_terminal()),
        )
    } else {
        error
    };
    let error = if dispatch == WriteDispatch::MayHaveBeenSent
        && !remote_status.is_some_and(|status| (400..500).contains(&status))
        && !evidence.text_reflects(CREATE_AMBIGUOUS)
    {
        let reason = error
            .api_error()
            .map_or_else(String::new, ApiError::go_text);
        let reason = if evidence.text_reflects(&reason) {
            ""
        } else {
            reason.as_str()
        };
        let end = reason.floor_char_boundary(512 - CREATE_AMBIGUOUS.len() - CREATE.id.len() - 4);
        let advice = if reason.is_empty() {
            format!("{}: {CREATE_AMBIGUOUS}", CREATE.id)
        } else {
            format!("{}: {CREATE_AMBIGUOUS}: {}", CREATE.id, &reason[..end])
        };
        if evidence.text_reflects(&advice) {
            error
        } else {
            error.with_outer_detail(crate::error::RecoveryAdvice::new(&advice))
        }
    } else {
        error
    };
    Failure::new(error, None, dispatch)
}

use crate::wire::product::{
    evidence::Evidence,
    guard::{Guarded, ReceiptClass, SourceSet},
    options::AttemptCheck,
};
use crate::{
    DEFAULT_PAGE, DEFAULT_PAGE_SIZE, Error, ErrorClass, Failure, List, PagedList, RequestContext,
    Secret,
};

use super::models::Policy;
use super::wire::{Envelope, EnvelopeDecode, Read, ReadStyle, api};
use super::*;

mod page;
pub(super) use page::parse_page;
use page::{incomplete_server_inventory, retain_page};

pub(super) const LIST_SERVERS: Read =
    Read::new("compute.ListServers", "v2/{}/servers", ReadStyle::Server);
const CREATE_INVENTORY: Read = Read::new(
    LIST_SERVERS.id,
    LIST_SERVERS.template,
    ReadStyle::CreateInventory,
);
pub(super) const GET_SERVER: Read =
    Read::new("compute.GetServer", "v2/{}/servers/{}", ReadStyle::Server);
pub(super) const GET_SERVER_ABSENCE: crate::wire::product::absence::AbsenceRoute =
    crate::wire::product::absence::AbsenceRoute::in_project(
        GET_SERVER.id,
        "GET",
        GET_SERVER.template,
    );
const CONSOLE: Read = Read::new(
    "compute.GetServerConsoleLog",
    "v2/{}/servers/{}/console-log",
    ReadStyle::Console,
);
const LIST_KEYS: Read = Read::new("compute.ListSSHKeys", "v2/{}/sshKeys", ReadStyle::Server);
const GET_KEY: Read = Read::new("compute.GetSSHKey", "v2/{}/sshKeys/{}", ReadStyle::Server);
pub(super) const LIST_GROUPS: Read = Read::new(
    "compute.ListServerGroups",
    "v2/{}/serverGroups",
    ReadStyle::Server,
);
const GET_GROUP: Read = Read::new(
    "compute.GetServerGroup",
    "v2/{}/serverGroups/{}",
    ReadStyle::Plain,
);
const LIST_POLICIES: Read = Read::new(
    "compute.ListServerGroupPolicies",
    "v2/{}/serverGroups/policies",
    ReadStyle::Plain,
);
const LIST_OS_IMAGES: Read = Read::new("compute.ListOSImages", "v1/{}/images/os", ReadStyle::Plain);
const LIST_GPU_IMAGES: Read = Read::new(
    "compute.ListGPUImages",
    "v1/{}/images/gpu",
    ReadStyle::Plain,
);
const LIST_USER_IMAGES: Read = Read::new(
    "compute.ListUserImages",
    "v2/{}/user-images",
    ReadStyle::Plain,
);

#[expect(
    clippy::result_large_err,
    reason = "The public API returns Failure by value"
)]
impl Client {
    /// Reads one page of server inventory.
    pub async fn list_servers(
        &self,
        ctx: &RequestContext,
        input: ListServersInput,
    ) -> Result<ListServersOutput, Failure<ListServersOutput>> {
        crate::wire::product::exit::finish!("compute.ListServers", async {
            crate::wire::product::exit::record_origins!(self.session, input, ListServersInput; page, size);
            let mut evidence = Evidence::new();
            let page = self
                .server_page(ctx, input.page, input.size, &mut evidence)
                .await?;
            retain_page(page, &LIST_SERVERS, &evidence)
        })
    }

    pub(super) async fn server_page<O>(
        &self,
        ctx: &RequestContext,
        page: i64,
        size: i64,
        evidence: &mut Evidence,
    ) -> Result<PagedList<Server>, Failure<O>> {
        let ctx = self.server_deadline(ctx);
        let [page, size] = page_query(page, size);
        self.read_projected(
            &ctx,
            &LIST_SERVERS,
            &[],
            &[("page", &page), ("size", &size)],
            evidence,
            |envelope, evidence| parse_page(envelope, &LIST_SERVERS, evidence, true, false),
        )
        .await
    }

    pub(super) async fn server_page_source<O>(
        &self,
        ctx: &RequestContext,
        page: i64,
        size: i64,
        evidence: &mut Evidence,
        attempt_check: Option<AttemptCheck<'_>>,
        sources: &SourceSet,
    ) -> Result<Guarded<PagedList<Server>>, Failure<O>> {
        let ctx = self.server_deadline(ctx);
        let [page, size] = page_query(page, size);
        self.read_guard_source(
            &ctx,
            &CREATE_INVENTORY,
            (&[], &[("page", &page), ("size", &size)]),
            evidence,
            (sources, ReceiptClass::Page, attempt_check),
            |envelope, evidence| parse_page(envelope, &CREATE_INVENTORY, evidence, true, true),
        )
        .await
        .map_err(|error: Failure<O>| {
            if error.error().internal_detail::<EnvelopeDecode>().is_some() {
                incomplete_server_inventory(evidence)
            } else {
                error
            }
        })
    }

    /// Reads the server identified by the input.
    pub async fn get_server(
        &self,
        ctx: &RequestContext,
        input: GetServerInput,
    ) -> Result<GetServerOutput, Failure<GetServerOutput>> {
        crate::wire::product::exit::finish!("compute.GetServer", async {
            crate::wire::product::exit::record_origins_unset!(self.session, input; server_id);
            let mut evidence = Evidence::new();
            let server = self
                .server_detail(ctx, &input.server_id, &mut evidence)
                .await?;
            Ok(GetServerOutput {
                server: GET_SERVER.retain(server, &evidence)?,
            })
        })
    }

    pub(super) async fn server_detail<O>(
        &self,
        ctx: &RequestContext,
        id: &str,
        evidence: &mut Evidence,
    ) -> Result<Server, Failure<O>> {
        GET_SERVER.path("ServerID", id).map_err(failure)?;
        let ctx = self.server_deadline(ctx);
        let server: Server = self
            .read_with_sources(
                &ctx,
                &GET_SERVER,
                &[id],
                "data",
                evidence,
                &SourceSet::default(),
            )
            .await?;
        if server.uuid != id {
            return Err(failure(GET_SERVER.invalid(evidence)));
        }
        Ok(server)
    }

    pub(super) async fn server_guard_source<O>(
        &self,
        ctx: &RequestContext,
        id: &str,
        evidence: &mut Evidence,
        attempt_check: Option<AttemptCheck<'_>>,
        sources: &SourceSet,
    ) -> Result<Guarded<Server>, Failure<O>> {
        self.server_guard_source_locked(ctx, id, evidence, (attempt_check, sources, None))
            .await
    }

    pub(super) async fn server_guard_source_locked<O>(
        &self,
        ctx: &RequestContext,
        id: &str,
        evidence: &mut Evidence,
        (attempt_check, sources, target_lock): (
            Option<AttemptCheck<'_>>,
            &SourceSet,
            Option<&crate::wire::product::target_lock::TargetLock>,
        ),
    ) -> Result<Guarded<Server>, Failure<O>> {
        GET_SERVER.path("ServerID", id).map_err(failure)?;
        let ctx = self.server_deadline(ctx);
        self.read_guard_source_locked(
            &ctx,
            &GET_SERVER,
            (&[id], &[]),
            evidence,
            (sources, ReceiptClass::Ordinary, attempt_check, target_lock),
            |envelope, evidence| {
                let server: Server = envelope.field("data", &GET_SERVER, evidence)?;
                if server.uuid != id {
                    return Err(failure(GET_SERVER.invalid(evidence)));
                }
                Ok(server)
            },
        )
        .await
    }

    /// Reads the server console log into a redacted secret value.
    pub async fn get_server_console_log(
        &self,
        ctx: &RequestContext,
        input: GetServerConsoleLogInput,
    ) -> Result<GetServerConsoleLogOutput, Failure<GetServerConsoleLogOutput>> {
        crate::wire::product::exit::finish!("compute.GetServerConsoleLog", async {
            crate::wire::product::exit::record_origins_unset!(self.session, input; server_id);
            CONSOLE
                .path("ServerID", &input.server_id)
                .map_err(failure)?;
            let mut evidence = Evidence::new();
            let log: Option<Secret> = self
                .read_projected(
                    ctx,
                    &CONSOLE,
                    &[&input.server_id],
                    &[],
                    &mut evidence,
                    |envelope, evidence| {
                        envelope
                            .field::<Option<String>, _>("data", &CONSOLE, evidence)?
                            .map(|log| CONSOLE.retain(log, evidence).map(Secret::new))
                            .transpose()
                    },
                )
                .await?;
            let log = log.ok_or_else(|| failure(CONSOLE.invalid(&evidence)))?;
            Ok(GetServerConsoleLogOutput { log })
        })
    }

    /// Reads one page of public SSH keys.
    pub async fn list_ssh_keys(
        &self,
        ctx: &RequestContext,
        input: ListSshKeysInput,
    ) -> Result<ListSshKeysOutput, Failure<ListSshKeysOutput>> {
        crate::wire::product::exit::finish!("compute.ListSSHKeys", async {
            crate::wire::product::exit::record_origins!(self.session, input, ListSshKeysInput; name, page, size);
            let [page, size] = page_query(input.page, input.size);
            let mut evidence = Evidence::new();
            let page = self
                .read_projected(
                    ctx,
                    &LIST_KEYS,
                    &[],
                    &[("name", &input.name), ("page", &page), ("size", &size)],
                    &mut evidence,
                    |envelope, evidence| parse_page(envelope, &LIST_KEYS, evidence, false, false),
                )
                .await?;
            retain_page(page, &LIST_KEYS, &evidence)
        })
    }

    /// Reads the public SSH key identified by the input.
    pub async fn get_ssh_key(
        &self,
        ctx: &RequestContext,
        input: GetSshKeyInput,
    ) -> Result<GetSshKeyOutput, Failure<GetSshKeyOutput>> {
        crate::wire::product::exit::finish!("compute.GetSSHKey", async {
            crate::wire::product::exit::record_origins_unset!(self.session, input; ssh_key_id);
            GET_KEY
                .path("SSHKeyID", &input.ssh_key_id)
                .map_err(failure)?;
            let mut evidence = Evidence::new();
            let ssh_key: SshKey = self
                .read_with_sources(
                    ctx,
                    &GET_KEY,
                    &[&input.ssh_key_id],
                    "data",
                    &mut evidence,
                    &SourceSet::default(),
                )
                .await?;
            if ssh_key.id.is_empty() {
                return Err(failure(not_found(
                    &GET_KEY,
                    "ssh key",
                    &input.ssh_key_id,
                    &evidence,
                )));
            }
            Ok(GetSshKeyOutput {
                ssh_key: GET_KEY.retain(ssh_key, &evidence)?,
            })
        })
    }

    /// Reads one page of server groups.
    pub async fn list_server_groups(
        &self,
        ctx: &RequestContext,
        input: ListServerGroupsInput,
    ) -> Result<ListServerGroupsOutput, Failure<ListServerGroupsOutput>> {
        crate::wire::product::exit::finish!("compute.ListServerGroups", async {
            crate::wire::product::exit::record_origins!(self.session, input, ListServerGroupsInput; name, offset, limit);
            let mut evidence = Evidence::new();
            let page = self.group_page(ctx, &input, &mut evidence).await?;
            retain_page(page, &LIST_GROUPS, &evidence)
        })
    }

    pub(super) async fn group_page<O>(
        &self,
        ctx: &RequestContext,
        input: &ListServerGroupsInput,
        evidence: &mut Evidence,
    ) -> Result<PagedList<ServerGroup>, Failure<O>> {
        let offset = input.offset.max(0).to_string();
        let limit = positive_or(input.limit, DEFAULT_PAGE_SIZE).to_string();
        self.read_projected(
            ctx,
            &LIST_GROUPS,
            &[],
            &[
                ("limit", &limit),
                ("name", &input.name),
                ("offset", &offset),
            ],
            evidence,
            |envelope, evidence| parse_page(envelope, &LIST_GROUPS, evidence, true, false),
        )
        .await
    }

    pub(super) async fn group_page_source<O>(
        &self,
        ctx: &RequestContext,
        input: &ListServerGroupsInput,
        evidence: &mut Evidence,
        sources: &SourceSet,
    ) -> Result<Guarded<PagedList<ServerGroup>>, Failure<O>> {
        let offset = input.offset.max(0).to_string();
        let limit = positive_or(input.limit, DEFAULT_PAGE_SIZE).to_string();
        self.read_guard_source(
            ctx,
            &LIST_GROUPS,
            (
                &[],
                &[
                    ("limit", &limit),
                    ("name", &input.name),
                    ("offset", &offset),
                ],
            ),
            evidence,
            (sources, ReceiptClass::Page, None),
            |envelope, evidence| parse_page(envelope, &LIST_GROUPS, evidence, true, false),
        )
        .await
    }

    /// Reads the server group identified by the input.
    pub async fn get_server_group(
        &self,
        ctx: &RequestContext,
        input: GetServerGroupInput,
    ) -> Result<GetServerGroupOutput, Failure<GetServerGroupOutput>> {
        crate::wire::product::exit::finish!("compute.GetServerGroup", async {
            crate::wire::product::exit::record_origins_unset!(self.session, input; server_group_id);
            let mut evidence = Evidence::new();
            let group = self
                .group_detail(ctx, &input.server_group_id, &mut evidence)
                .await?;
            Ok(GetServerGroupOutput {
                server_group: GET_GROUP.retain(group, &evidence)?,
            })
        })
    }

    pub(super) async fn group_detail<O>(
        &self,
        ctx: &RequestContext,
        id: &str,
        evidence: &mut Evidence,
    ) -> Result<ServerGroup, Failure<O>> {
        GET_GROUP.path("ServerGroupID", id).map_err(failure)?;
        let group: ServerGroup = self
            .read_with_sources(
                ctx,
                &GET_GROUP,
                &[id],
                "data",
                evidence,
                &SourceSet::default(),
            )
            .await?;
        if group.uuid.is_empty() {
            return Err(failure(not_found(&GET_GROUP, "server group", id, evidence)));
        }
        Ok(group)
    }

    pub(super) async fn group_detail_source<O>(
        &self,
        ctx: &RequestContext,
        id: &str,
        evidence: &mut Evidence,
        sources: &SourceSet,
    ) -> Result<Guarded<ServerGroup>, Failure<O>> {
        GET_GROUP.path("ServerGroupID", id).map_err(failure)?;
        self.read_guard_source(
            ctx,
            &GET_GROUP,
            (&[id], &[]),
            evidence,
            (sources, ReceiptClass::Ordinary, None),
            |envelope, evidence| {
                let group: ServerGroup = envelope.field("data", &GET_GROUP, evidence)?;
                if group.uuid.is_empty() {
                    return Err(failure(not_found(&GET_GROUP, "server group", id, evidence)));
                }
                Ok(group)
            },
        )
        .await
    }

    /// Lists server-group placement policies and their localized descriptions.
    pub async fn list_server_group_policies(
        &self,
        ctx: &RequestContext,
        _: ListServerGroupPoliciesInput,
    ) -> Result<ListServerGroupPoliciesOutput, Failure<ListServerGroupPoliciesOutput>> {
        crate::wire::product::exit::finish!("compute.ListServerGroupPolicies", async {
            #[cfg(any(test, feature = "test-support"))]
            self.session.record_origin_input(&(), Some(&()));
            let mut evidence = Evidence::new();
            let rows: Vec<Policy> = self
                .read_with_sources(
                    ctx,
                    &LIST_POLICIES,
                    &[],
                    "data",
                    &mut evidence,
                    &SourceSet::default(),
                )
                .await?;
            let rows = LIST_POLICIES.retain(rows, &evidence)?;
            let items = rows
                .into_iter()
                .map(|row| ServerGroupPolicy {
                    name: row.name,
                    uuid: row.uuid,
                    status: row.status,
                    description: String::new(),
                    description_vi: String::new(),
                    descriptions: [("en", row.description), ("vi", row.description_vi)]
                        .into_iter()
                        .filter(|(key, _)| !evidence.text_reflects(key))
                        .map(|(key, value)| (key.into(), value))
                        .collect(),
                })
                .collect();
            Ok(List { items })
        })
    }

    /// Lists operating system images, optionally filtered by network zone.
    pub async fn list_os_images(
        &self,
        ctx: &RequestContext,
        input: ListOsImagesInput,
    ) -> Result<ListOsImagesOutput, Failure<ListOsImagesOutput>> {
        crate::wire::product::exit::finish!("compute.ListOSImages", async {
            crate::wire::product::exit::record_origins!(self.session, input, ListOsImagesInput; zone_id);
            let query = [("zoneId", input.zone_id.as_str())];
            self.images(
                ctx,
                &LIST_OS_IMAGES,
                if input.zone_id.is_empty() {
                    &[]
                } else {
                    &query
                },
            )
            .await
        })
    }

    /// Lists GPU images in the selected project.
    pub async fn list_gpu_images(
        &self,
        ctx: &RequestContext,
        _: ListGpuImagesInput,
    ) -> Result<ListGpuImagesOutput, Failure<ListGpuImagesOutput>> {
        crate::wire::product::exit::finish!("compute.ListGPUImages", async {
            #[cfg(any(test, feature = "test-support"))]
            self.session.record_origin_input(&(), Some(&()));
            self.images(ctx, &LIST_GPU_IMAGES, &[]).await
        })
    }

    async fn images(
        &self,
        ctx: &RequestContext,
        read: &Read,
        query: &[(&str, &str)],
    ) -> Result<List<OsImage>, Failure<List<OsImage>>> {
        let mut evidence = Evidence::new();
        let items: Vec<OsImage> = self
            .read_projected(
                ctx,
                read,
                &[],
                query,
                &mut evidence,
                |envelope, evidence| envelope.field("images", read, evidence),
            )
            .await?;
        Ok(List {
            items: read.retain(items, &evidence)?,
        })
    }

    /// Reads one page of custom images.
    pub async fn list_user_images(
        &self,
        ctx: &RequestContext,
        input: ListUserImagesInput,
    ) -> Result<ListUserImagesOutput, Failure<ListUserImagesOutput>> {
        crate::wire::product::exit::finish!("compute.ListUserImages", async {
            crate::wire::product::exit::record_origins!(self.session, input, ListUserImagesInput; page, size);
            let [page, size] = page_query(input.page, input.size);
            let mut evidence = Evidence::new();
            let page = self
                .read_projected(
                    ctx,
                    &LIST_USER_IMAGES,
                    &[],
                    &[("page", &page), ("size", &size)],
                    &mut evidence,
                    |envelope, evidence| {
                        parse_page(envelope, &LIST_USER_IMAGES, evidence, false, false)
                    },
                )
                .await?;
            retain_page(page, &LIST_USER_IMAGES, &evidence)
        })
    }
}

pub(super) fn group_read_error(operation: &'static str, evidence: &Evidence) -> Error {
    api(
        operation,
        Some(200),
        "InvalidResponse",
        "invalid server group response; body withheld",
        evidence,
    )
}

fn not_found(read: &Read, noun: &str, id: &str, evidence: &Evidence) -> Error {
    let text = format!("vngcloud: not found: {}: {noun} {id}", read.id);
    Error::new(ErrorClass::NotFound).with_cause(api("", None, "NotFound", &text, evidence))
}

fn page_query(page: i64, size: i64) -> [String; 2] {
    [
        positive_or(page, DEFAULT_PAGE).to_string(),
        positive_or(size, DEFAULT_PAGE_SIZE).to_string(),
    ]
}

fn positive_or(value: i64, default: i64) -> i64 {
    if value > 0 { value } else { default }
}

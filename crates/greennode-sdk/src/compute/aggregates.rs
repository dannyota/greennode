use std::collections::HashSet;

use crate::wire::product::{
    evidence::Evidence,
    guard::{Guarded, ReceiptClass, SourceSet, decide_with_sources},
    options::PathIds,
};
use crate::{Failure, List, PagedList, RequestContext};

use super::inventory::{LIST_GROUPS, LIST_SERVERS, parse_page};
use super::wire::{Read, ReadStyle};
use super::*;

const SECURITY: Read = Read::new("compute.ListServerSecurityGroups", "", ReadStyle::Server);
const MEMBERS: Read = Read::new("compute.ListServerGroupMembers", "", ReadStyle::Server);

#[expect(
    clippy::result_large_err,
    reason = "The public API returns Failure by value"
)]
impl Client {
    /// Lists the security groups attached to servers throughout the project.
    pub async fn list_server_security_groups(
        &self,
        ctx: &RequestContext,
        _: ListServerSecurityGroupsInput,
    ) -> Result<ListServerSecurityGroupsOutput, Failure<ListServerSecurityGroupsOutput>> {
        crate::wire::product::exit::finish!("compute.ListServerSecurityGroups", async {
            #[cfg(any(test, feature = "test-support"))]
            self.session.record_origin_input(&(), Some(&()));
            let mut evidence = Evidence::new();
            let mut walk = Inventory::default();
            let mut items = Vec::new();
            for page in 1..=50 {
                let ctx = self.server_deadline(ctx);
                let rows = self
                    .read_source(
                        &ctx,
                        &LIST_SERVERS,
                        &[
                            ("page", &page.to_string()),
                            ("size", &crate::DEFAULT_PAGE_SIZE.to_string()),
                        ],
                        &mut evidence,
                        (
                            walk.sources().map_err(|error| failure(*error))?,
                            ReceiptClass::Page,
                        ),
                        |envelope, evidence| {
                            parse_page::<Server, _>(envelope, &LIST_SERVERS, evidence, true, false)
                        },
                    )
                    .await?;
                let rows = walk.bind(rows, &evidence)?;
                let complete = walk
                    .account(page, &rows, |row| &row.uuid)
                    .ok_or_else(|| failure(SECURITY.invalid(&evidence)))?;
                for row in rows.items {
                    let groups = row
                        .security_groups
                        .filter(|groups| distinct(groups, |group| &group.uuid))
                        .ok_or_else(|| failure(SECURITY.invalid(&evidence)))?;
                    items.extend(groups.into_iter().map(|group| ServerSecurityGroup {
                        server_id: row.uuid.clone(),
                        name: group.name,
                        uuid: group.uuid,
                    }));
                }
                if complete {
                    return walk.finish(items, &SECURITY, &evidence);
                }
            }
            Err(failure(SECURITY.invalid(&evidence)))
        })
    }

    /// Lists group memberships throughout the selected project.
    pub async fn list_server_group_members(
        &self,
        ctx: &RequestContext,
        _: ListServerGroupMembersInput,
    ) -> Result<ListServerGroupMembersOutput, Failure<ListServerGroupMembersOutput>> {
        crate::wire::product::exit::finish!("compute.ListServerGroupMembers", async {
            #[cfg(any(test, feature = "test-support"))]
            self.session.record_origin_input(&(), Some(&()));
            let mut evidence = Evidence::new();
            let mut walk = Inventory::default();
            let mut items = Vec::new();
            for page in 1..=50 {
                let rows = self
                    .read_source(
                        ctx,
                        &LIST_GROUPS,
                        &[
                            ("limit", &crate::DEFAULT_PAGE_SIZE.to_string()),
                            ("name", ""),
                            ("offset", &walk.count.to_string()),
                        ],
                        &mut evidence,
                        (
                            walk.sources().map_err(|error| failure(*error))?,
                            ReceiptClass::Page,
                        ),
                        |envelope, evidence| {
                            parse_page::<ServerGroup, _>(
                                envelope,
                                &LIST_GROUPS,
                                evidence,
                                true,
                                false,
                            )
                        },
                    )
                    .await?;
                let rows = walk.bind(rows, &evidence)?;
                let complete = walk
                    .account(page, &rows, |row| &row.uuid)
                    .ok_or_else(|| failure(LIST_GROUPS.invalid(&evidence)))?;
                for row in rows.items {
                    let servers = row
                        .servers
                        .filter(|servers| distinct(servers, |server| &server.uuid))
                        .ok_or_else(|| failure(MEMBERS.invalid(&evidence)))?;
                    items.extend(servers.into_iter().map(|server| ServerGroupMembership {
                        server_group_id: row.uuid.clone(),
                        name: server.name,
                        uuid: server.uuid,
                    }));
                }
                if complete {
                    return walk.finish(items, &MEMBERS, &evidence);
                }
            }
            Err(failure(LIST_GROUPS.invalid(&evidence)))
        })
    }
}

#[derive(Default)]
struct Inventory {
    meta: Option<(i64, i64, i64)>,
    count: i64,
    ids: HashSet<String>,
    start: SourceSet,
    pages: Option<Guarded<()>>,
}

#[expect(
    clippy::result_large_err,
    reason = "The public API returns Failure by value"
)]
impl Inventory {
    fn sources(&self) -> Result<&SourceSet, Box<crate::Error>> {
        self.pages
            .as_ref()
            .map_or(Ok(&self.start), Guarded::sources)
    }

    fn bind<T, O>(&mut self, page: Guarded<T>, evidence: &Evidence) -> Result<T, Failure<O>> {
        let (rows, source) = page
            .into_checked_parts(evidence)
            .map_err(|error| failure(*error))?;
        self.pages = Some(match self.pages.take() {
            Some(pages) => source.with_proofs_of(&pages),
            None => source,
        });
        Ok(rows)
    }

    fn finish<T: crate::model::wire::WireField>(
        &self,
        items: Vec<T>,
        read: &Read,
        evidence: &Evidence,
    ) -> Result<List<T>, Failure<List<T>>> {
        let sources = self.sources().map_err(|error| failure(*error))?;
        decide_with_sources(evidence, sources, |decision| {
            Ok(List {
                items: read.retain(items, decision.evidence())?,
            })
        })
        .map_err(|error| failure(*error))?
    }

    fn account<T>(
        &mut self,
        page: i64,
        result: &PagedList<T>,
        id: impl Fn(&T) -> &str,
    ) -> Option<bool> {
        let PagedList {
            page: actual,
            total_page,
            total_item,
            page_size,
            items,
        } = result;
        let meta = (*total_page, *total_item, *page_size);
        let len = i64::try_from(items.len()).ok()?;
        if *actual != page
            || *page_size <= 0
            || !(0..=50).contains(total_page)
            || !(0..=500_000).contains(total_item)
            || len > *page_size
            || (*total_item > 0 && (*total_page == 0 || len == 0))
            || *self.meta.get_or_insert(meta) != meta
        {
            return None;
        }
        if !items.iter().all(|row| {
            let id = id(row);
            PathIds::WithUnderscore.allows(id) && self.ids.insert(id.to_owned())
        }) {
            return None;
        }
        self.count += len;
        let complete = page >= *total_page;
        (self.count <= *total_item && (!complete || self.count == *total_item)).then_some(complete)
    }
}

fn distinct<T>(items: &[T], id: impl Fn(&T) -> &str) -> bool {
    let mut seen = HashSet::new();
    items.iter().all(|item| {
        let id = id(item);
        PathIds::WithUnderscore.allows(id) && seen.insert(id)
    })
}

use super::*;
use crate::monitor::{log_project_writes, mutation::Mutation, settlement, wire};

impl Client {
    pub(in crate::monitor) async fn log_project_page_guard(
        &self,
        ctx: &RequestContext,
        mutation: &Mutation,
        name: &str,
        page: i64,
        evidence: &mut Evidence,
        sources: &SourceSet,
    ) -> Result<(PagedList<LogProject>, SourceSet), Error> {
        let read = wire::Read {
            id: mutation.id,
            ..LIST
        };
        let page = page.to_string();
        let query = [("page", page.as_str()), ("size", "100"), ("query", name)];
        self.read_source(
            ctx,
            &read,
            (&[], &query),
            evidence,
            ReadGuards {
                sources: Some(sources),
                ..ReadGuards::page()
            },
            |raw, evidence| {
                let wire: ProjectPage = wire::decode_typed(&raw, &GUARDED_PAGE, &read, evidence)?;
                let ProjectPage {
                    items: Some(items),
                    page: Some(page),
                    size: Some(page_size),
                    total: Some(total_item),
                    pages: Some(total_page),
                } = wire
                else {
                    return Err(settlement::name_failure(mutation, evidence));
                };
                if items
                    .iter()
                    .any(|project| !log_project_writes::safe_project_guard(project, evidence))
                {
                    return Err(mutation.invalid(200, evidence));
                }
                Ok(PagedList {
                    items,
                    page,
                    page_size,
                    total_item,
                    total_page,
                })
            },
        )
        .await
    }
}

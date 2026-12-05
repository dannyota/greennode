use super::LIST_PROJECTS;
use crate::wire::product::{
    operation::Operation,
    redirect::{Classification, Retry},
    retry,
};
use crate::{Error, ErrorClass, Project};
use http::{Method, StatusCode};

pub(super) fn select(
    projects: Vec<Project>,
    region: &str,
    selected: Option<&Project>,
) -> Result<Project, Box<Error>> {
    let mut matches = projects.into_iter();
    if let Some(selected) = selected {
        return Ok(matches
            .find(|project| project.id == selected.id)
            .unwrap_or_else(|| Project {
                id: selected.id.clone(),
                region: region.to_owned(),
                ..Default::default()
            }));
    }
    let project = matches
        .next()
        .ok_or_else(|| Box::new(Error::new(ErrorClass::ProjectNotFound)))?;
    if matches.next().is_some() {
        return Err(Box::new(Error::new(ErrorClass::ProjectAmbiguous)));
    }
    Ok(project)
}

pub(super) fn select_locked(
    projects: Vec<Project>,
    selected: Option<&Project>,
) -> Result<Project, Box<Error>> {
    let mut matches = projects
        .into_iter()
        .filter(|project| selected.is_none_or(|selected| selected.id == project.id));
    let project = matches
        .next()
        .ok_or_else(|| super::invalid_response(StatusCode::OK))?;
    if matches.next().is_some() {
        return Err(super::invalid_response(StatusCode::OK));
    }
    Ok(project)
}

pub(super) fn projects_operation() -> Operation {
    Operation {
        id: LIST_PROJECTS,
        template: "v1/projects",
        method: Method::GET,
        class: Classification::Read,
        retry: Retry::Repeatable,
        success: &[StatusCode::OK],
        cap: 8 << 20,
        allow_recovery: true,
        allow_empty: false,
        no_output: false,
        keep_status: false,
        raw_body: false,
        overflow_overrides_status: false,
        sensitive: true,
        reflection: crate::wire::product::operation::Reflection::Refuse,
        no_redirect: true,
        report_redirect: true,
        retry_config: retry::Config::default(),
    }
}

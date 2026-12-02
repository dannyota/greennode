use super::{Catalog, IMAGES, Product, Request, array, exact, unique, value, wire_field};
use crate::wire::product::guard::{Guarded, SourceSet};
use crate::{Error, quote::request::invalid, wire::product::options::PathIds};
use serde::Deserialize;
use serde_json::Value;

const IMAGES_ROUTE: &str = "v1/{}/images/os";

#[derive(Clone, Debug, Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Image {
    #[serde(default, deserialize_with = "wire_field")]
    pub(crate) id: String,
    #[serde(default, deserialize_with = "wire_field")]
    pub(crate) image_type: String,
    #[serde(default, deserialize_with = "wire_field")]
    pub(crate) image_version: String,
    licence: Option<Value>,
    package_limit: Option<serde_json::Map<String, Value>>,
}

impl Image {
    pub(crate) fn unlicensed_ubuntu(&self) -> bool {
        crate::go_text::go_equal_fold(&self.image_type, "ubuntu")
            && self.licence.as_ref().and_then(Value::as_bool) == Some(false)
    }

    #[allow(dead_code, reason = "Shared OS-image minima for compute pricing")]
    pub(crate) fn minimum_cpu(&self) -> Option<i64> {
        self.package_limit.as_ref()?.get("cpu")?.as_i64()
    }

    #[allow(dead_code, reason = "Shared OS-image minima for compute pricing")]
    pub(crate) fn minimum_memory(&self) -> Option<i64> {
        self.package_limit.as_ref()?.get("memory")?.as_i64()
    }

    pub(crate) fn root_minimum(&self) -> Option<i64> {
        self.package_limit
            .as_ref()?
            .get("diskSize")?
            .as_i64()
            .filter(|size| *size > 0)
    }
}

impl Catalog<'_> {
    pub(crate) async fn images(
        &mut self,
        project: &str,
        zone: &str,
    ) -> Result<Vec<Image>, Box<Error>> {
        let raw = self
            .regional(
                IMAGES,
                IMAGES,
                IMAGES_ROUTE,
                &[project],
                &[("zoneId", zone)],
            )
            .await?;
        let rows = decode_images(&raw)?;
        self.rows(rows.len())?;
        self.retain_operands(IMAGES, &rows)?;
        Ok(rows)
    }

    pub(crate) async fn images_source(
        &mut self,
        project: &str,
        zone: &str,
        sources: &SourceSet,
    ) -> Result<Guarded<Vec<Image>>, Box<Error>> {
        self.guard_source(
            Request {
                operation: IMAGES,
                template: IMAGES_ROUTE,
                product: Product::Regional,
                path: &[project],
                query: &[("zoneId", zone)],
                body: None,
            },
            IMAGES,
            sources,
            |raw| {
                let rows = decode_images(&value(IMAGES, raw)?)?;
                let count = rows.len();
                Ok((rows, count))
            },
        )
        .await
    }
}

fn decode_images(raw: &Value) -> Result<Vec<Image>, Box<Error>> {
    let rows: Vec<Image> = array(
        IMAGES,
        raw,
        Some("images"),
        &["id", "imageType", "imageVersion", "licence", "packageLimit"],
    )?;
    unique(
        IMAGES,
        rows.iter().map(|row| row.id.as_str()),
        PathIds::Strict,
    )?;
    for row in &rows {
        if row.image_type.is_empty() || row.image_version.is_empty() {
            return Err(invalid(IMAGES, 200));
        }
        if let Some(limits) = &row.package_limit {
            exact(IMAGES, limits, &["cpu", "memory", "diskSize"])?;
        }
    }
    Ok(rows)
}

impl crate::wire::product::output::PublicOutput for Image {
    fn public_reflects(
        &self,
        scan: &crate::wire::product::output::FieldScan<'_>,
        identifier: bool,
    ) -> bool {
        scan.field(&self.id, true, "id", "id")
            || scan.field(&self.image_type, identifier, "", "")
            || scan.field(&self.image_version, identifier, "", "")
            || scan.field(&self.licence, identifier, "", "")
            || scan.field(&self.minimum_cpu(), identifier, "", "")
            || scan.field(&self.minimum_memory(), identifier, "", "")
            || scan.field(&self.root_minimum(), identifier, "", "")
    }
}

use super::*;

crate::error::debug_record!(QuotaIds unit);

impl crate::wire::product::output::PublicOutput for QuotaIds {
    fn public_reflects(
        &self,
        scan: &crate::wire::product::output::FieldScan<'_>,
        identifier: bool,
    ) -> bool {
        scan.field(&self.id, identifier, "id", "id")
            || scan.field(&self.package_id, identifier, "package_id", "package_id")
            || scan.field(&self.status, identifier, "status", "status")
    }
}

crate::error::debug_record!(DecodedQuota unit);

impl crate::wire::product::output::PublicOutput for DecodedQuota {
    fn public_reflects(
        &self,
        scan: &crate::wire::product::output::FieldScan<'_>,
        identifier: bool,
    ) -> bool {
        scan.field(&self.id_fields, identifier, "id_fields", "id_fields")
            || scan.field(&self.name, identifier, "name", "name")
            || scan.field(&self.quota_type, identifier, "quota_type", "quota_type")
            || scan.field(&self.start_time, identifier, "start_time", "start_time")
            || scan.field(&self.end_time, identifier, "end_time", "end_time")
            || scan.field(&self.created_at, identifier, "created_at", "created_at")
            || scan.field(&self.updated_at, identifier, "updated_at", "updated_at")
            || scan.field(&self.auto_renew, identifier, "auto_renew", "auto_renew")
            || scan.field(&self.poc, identifier, "poc", "poc")
            || scan.field(&self.system, identifier, "system", "system")
            || scan.field(
                &self.auto_renew_period,
                identifier,
                "auto_renew_period",
                "auto_renew_period",
            )
    }
}

crate::error::debug_record!(Detail unit);

impl crate::wire::product::output::PublicOutput for Detail {
    fn public_reflects(
        &self,
        scan: &crate::wire::product::output::FieldScan<'_>,
        identifier: bool,
    ) -> bool {
        scan.field(&self.class_id, identifier, "class_id", "class_id")
            || scan.field(&self.class_name, identifier, "class_name", "class_name")
            || scan.field(&self.tier_name, identifier, "tier_name", "tier_name")
            || scan.field(&self.api, identifier, "api", "api")
            || scan.field(&self.location, identifier, "location", "location")
            || scan.field(&self.price, identifier, "price", "price")
            || self
                .limits
                .iter()
                .any(|limit| scan.field(limit, identifier, "limits", "limits"))
    }
}

crate::error::debug_record!(NotificationPackage unit);

impl crate::wire::product::output::PublicOutput for NotificationPackage {
    fn public_reflects(
        &self,
        scan: &crate::wire::product::output::FieldScan<'_>,
        identifier: bool,
    ) -> bool {
        scan.field(&self.id, identifier, "id", "id")
            || scan.field(&self.name, identifier, "name", "name")
            || scan.field(&self.price, identifier, "price", "price")
            || scan.field(&self.amount, identifier, "amount", "amount")
    }
}

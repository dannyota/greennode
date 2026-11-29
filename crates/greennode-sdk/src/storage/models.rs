use crate::model::wire::model;

model! {
    @ true;
    /// A vStorage region and its published endpoints.
    pub struct Region {
        /// Region identifier.
        id: String => "regionId", "ID";
        /// Catalog name.
        name: String => "regionName", "Name";
        /// Display name.
        displaying_name: String => "regionDisplayingName", "DisplayingName";
        /// Region description.
        description: String => "description", "Description";
        /// Storage backend.
        backend_type: String => "backendType", "BackendType";
        /// S3 endpoint host.
        s3_host: String => "s3Host", "S3Host";
        /// Storage API host.
        vos_api_host: String => "vosApiHost", "VOSAPIHost";
        /// Account endpoint URL.
        account_url: String => "accountUrl", "AccountURL";
        /// Authentication host.
        auth_host: String => "authHost", "AuthHost";
        /// Provider status.
        status: i64 => "status", "Status";
    }
}

model! {
    @ true;
    /// A regional vStorage project and its package settings.
    pub struct Project {
        /// Project identifier.
        id: String => "projectId", "ID";
        /// Project name.
        name: String => "projectName", "Name";
        /// Region identifier.
        region_id: String => "regionId", "RegionID";
        /// Region name.
        region_name: String => "regionName", "RegionName";
        /// Provider status.
        status: i64 => "status", "Status";
        /// Package quota in GB.
        total_quota: f64 => "totalQuota", "TotalQuota";
        /// Start time supplied by the provider.
        start_time: String => "startTime", "StartTime";
        /// End time supplied by the provider.
        end_time: String => "endTime", "EndTime";
        /// Package term in months.
        period: i64 => "period", "Period";
        /// Project type identifier.
        project_type: i64 => "projectType", "ProjectType";
        /// Project type name.
        project_type_name: String => "projectTypeName", "ProjectTypeName";
        /// Purchase type identifier.
        purchase_type_id: i64 => "purchaseTypeId", "PurchaseTypeID";
        /// Purchase type name.
        purchase_type_name: String => "purchaseTypeName", "PurchaseTypeName";
        /// Whether automatic renewal is enabled, when known.
        enable_auto_renew: Option<bool> => "enableAutoRenew", "EnableAutoRenew";
        /// Automatic renewal term, when reported.
        auto_renew_period: Option<i64> => "autoRenewPeriod", "AutoRenewPeriod";
    }
}

model! {
    @ true;
    /// S3 key metadata for a vStorage project.
    pub struct S3Key {
        /// Key identifier.
        user_key_id: String => "userKeyId", "UserKeyID";
        /// Public access key identifier.
        access_key: String => "accessKey", "AccessKey";
        /// Owning project identifier.
        project_id: String => "projectId", "ProjectID";
        /// Region identifier.
        region_id: String => "regionId", "RegionID";
        /// Owner identifier.
        user_id: String => "userId", "UserID";
        /// Attached principal, when present.
        sub_user_id: String => "subUserId", "SubUserID";
        /// Provider creation time.
        created_date: String => "createdDate", "CreatedDate";
        /// Provider status.
        status: i64 => "status", "Status";
    }
}

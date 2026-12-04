use super::Session;
#[cfg(any(test, feature = "test-support"))]
use super::{AuthKind, Base};

impl Session {
    pub(crate) fn locked_delete_endpoints_allowed(&self) -> bool {
        if !self.endpoint_overrides_used {
            return true;
        }
        #[cfg(any(test, feature = "test-support"))]
        {
            if !cfg!(debug_assertions)
                || self.explicit_auth_override
                || (matches!(
                    self.auth_kind(),
                    AuthKind::IamUser | AuthKind::ServiceAccount
                ) && !self.auth_fixture_registered)
            {
                return false;
            }
            use crate::testing::Product;
            let endpoints = &self.endpoints;
            let overrides = [
                (&endpoints.vserver, Some(Product::Vserver)),
                (&endpoints.vlb, Some(Product::Vlb)),
                (&endpoints.vnetwork, Some(Product::Vnetwork)),
                (
                    &endpoints.global_load_balancer,
                    Some(Product::GlobalLoadBalancer),
                ),
                (&endpoints.dns, Some(Product::Dns)),
                (
                    &endpoints.container_registry,
                    Some(Product::ContainerRegistry),
                ),
                (&endpoints.portal, Some(Product::Portal)),
                (&endpoints.signin, None),
                (&endpoints.dashboard, Some(Product::Dashboard)),
                (&endpoints.token, None),
                (&endpoints.billing, Some(Product::Billing)),
                (&endpoints.cdn_docs, Some(Product::CdnDocs)),
                (&endpoints.monitor, Some(Product::Monitor)),
                (&endpoints.iam, Some(Product::Iam)),
                (&endpoints.storage, Some(Product::Storage)),
                (&endpoints.cdn, Some(Product::Cdn)),
                (&endpoints.vks, Some(Product::Vks)),
                (&endpoints.vserver_backup, Some(Product::VserverBackup)),
                (&endpoints.backup_center, Some(Product::BackupCenter)),
                (&endpoints.database, Some(Product::Database)),
            ];
            return overrides.iter().all(|(endpoint, product)| {
                !endpoint.as_ref().is_some_and(Base::is_explicit_override)
                    || product.is_some_and(|product| self.is_write_fixture(product))
            });
        }
        #[cfg(not(any(test, feature = "test-support")))]
        false
    }
}

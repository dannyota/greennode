use super::{AuthKind, Base, Session};

impl Session {
    pub(crate) fn runtime_with_gate<'a>(
        &'a self,
        ctx: &'a crate::RequestContext,
        jitter: &'a mut (dyn FnMut() -> u64 + Send),
        gate: Option<&'a dyn crate::wire::product::decision::Gate>,
    ) -> Result<crate::wire::product::sender::Runtime<'a>, Box<crate::Error>> {
        let mut runtime = self.runtime(ctx, jitter)?;
        runtime.discovery = gate
            .and_then(|gate| gate.project_discovery())
            .or(runtime.discovery);
        Ok(runtime)
    }

    pub(crate) async fn require_decision_project_id(
        &self,
        ctx: &crate::RequestContext,
        evidence: &mut crate::wire::product::evidence::Evidence,
        sources: &crate::wire::product::guard::SourceSet,
    ) -> Result<(String, crate::wire::product::guard::SourceSet), Box<crate::Error>> {
        use crate::wire::product::{decision, operation};
        let route = decision::Route {
            operation: crate::discovery::LIST_PROJECTS,
            method: http::Method::GET,
            template: "v1/projects",
            product: "vserver",
            probe_project: true,
            recovery: true,
        };
        let exchange =
            decision::Exchange::new(self, ctx, route, self.configured_project_id(), sources)?
                .resolving_project();
        loop {
            match exchange.verify(evidence).await {
                Ok(verified) => {
                    let project = verified.project().ok_or_else(|| {
                        Box::new(operation::unsafe_guard_response(
                            crate::discovery::LIST_PROJECTS,
                        ))
                    })?;
                    return Ok((project.to_owned(), verified.sources().clone()));
                }
                Err(_) if exchange.restart() => continue,
                Err(error) => return Err(error),
            }
        }
    }

    pub(crate) async fn require_project_with_lock(
        &self,
        ctx: &crate::RequestContext,
        evidence: &mut crate::wire::product::evidence::Evidence,
        lock: &crate::wire::product::target_lock::TargetLock,
        sources: &crate::wire::product::guard::SourceSet,
    ) -> Result<crate::discovery::ProjectMetadata, Box<crate::Error>> {
        self.require_project_locked(
            ctx,
            evidence,
            lock,
            sources,
            crate::discovery::ProjectRead::GuardedMetadata,
        )
        .await
    }

    pub(crate) async fn require_project_for_bootstrap(
        &self,
        ctx: &crate::RequestContext,
        evidence: &mut crate::wire::product::evidence::Evidence,
        lock: &crate::wire::product::target_lock::TargetLock,
        sources: &crate::wire::product::guard::SourceSet,
    ) -> Result<crate::discovery::ProjectMetadata, Box<crate::Error>> {
        self.require_project_locked(
            ctx,
            evidence,
            lock,
            sources,
            crate::discovery::ProjectRead::DecisionBootstrap,
        )
        .await
    }

    async fn require_project_locked(
        &self,
        ctx: &crate::RequestContext,
        evidence: &mut crate::wire::product::evidence::Evidence,
        lock: &crate::wire::product::target_lock::TargetLock,
        sources: &crate::wire::product::guard::SourceSet,
        read: crate::discovery::ProjectRead,
    ) -> Result<crate::discovery::ProjectMetadata, Box<crate::Error>> {
        let mut jitter = || self.retry_jitter();
        let runtime = self.runtime_with_gate(ctx, &mut jitter, Some(lock))?;
        let discovery = runtime.discovery.ok_or_else(|| {
            Box::new(crate::wire::product::operation::unsafe_guard_response(
                crate::discovery::LIST_PROJECTS,
            ))
        })?;
        let base = self
            .endpoints()
            .vserver
            .as_ref()
            .ok_or_else(|| Box::new(crate::Error::new(crate::ErrorClass::InvalidConfig)))?;
        discovery
            .require_with_lock(
                runtime,
                base,
                self.bearer_source(),
                &self.region,
                read,
                evidence,
                None,
                Some((lock, sources)),
            )
            .await
            .and_then(crate::discovery::ProjectMetadata::from_selection)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn is_write_fixture(&self, product: crate::testing::Product) -> bool {
        (self.auth_kind() == AuthKind::Static
            || (cfg!(test)
                && self.auth_kind() == AuthKind::Custom
                && matches!(
                    product,
                    crate::testing::Product::Database
                        | crate::testing::Product::GlobalLoadBalancer
                        | crate::testing::Product::Vnetwork
                        | crate::testing::Product::Vserver
                        | crate::testing::Product::Vlb
                        | crate::testing::Product::Vks
                )))
            && self
                .product_fixtures
                .get()
                .is_some_and(|fixtures| fixtures.contains(&(product, true)))
    }

    #[cfg(any(test, feature = "test-support"))]
    fn is_locked_write_fixture(&self, product: crate::testing::Product) -> bool {
        self.is_write_fixture(product)
            || (cfg!(test)
                && (self.auth_kind() == AuthKind::Custom
                    || (self.auth_fixture_registered
                        && matches!(
                            self.auth_kind(),
                            AuthKind::IamUser | AuthKind::ServiceAccount
                        )))
                && self
                    .product_fixtures
                    .get()
                    .is_some_and(|fixtures| fixtures.contains(&(product, true))))
    }

    pub(crate) fn decision_endpoints_allowed(&self, product: &str, probe_project: bool) -> bool {
        let current = &self.endpoints;
        let defaults = &self.default_endpoints;
        let (resource, default_resource) = match product {
            "vserver" => (&current.vserver, &defaults.vserver),
            "glb" | "global_load_balancer" => (
                &current.global_load_balancer,
                &defaults.global_load_balancer,
            ),
            "vlb" => (&current.vlb, &defaults.vlb),
            "vnetwork" => (&current.vnetwork, &defaults.vnetwork),
            "dns" => (&current.dns, &defaults.dns),
            "container_registry" => (&current.container_registry, &defaults.container_registry),
            "portal" => (&current.portal, &defaults.portal),
            "dashboard" => (&current.dashboard, &defaults.dashboard),
            "billing" => (&current.billing, &defaults.billing),
            "monitor" => (&current.monitor, &defaults.monitor),
            "iam" => (&current.iam, &defaults.iam),
            "storage" => (&current.storage, &defaults.storage),
            "cdn" => (&current.cdn, &defaults.cdn),
            "vks" => (&current.vks, &defaults.vks),
            "vserver_backup" => (&current.vserver_backup, &defaults.vserver_backup),
            "backup_center" => (&current.backup_center, &defaults.backup_center),
            "database" => (&current.database, &defaults.database),
            _ => return false,
        };
        let same = |left: &Option<Base>, right: &Option<Base>| {
            left.as_ref().map(Base::configured_url) == right.as_ref().map(Base::configured_url)
        };
        if resource.is_none()
            || current.dashboard.is_none()
            || (probe_project && current.vserver.is_none())
            || !same(&current.signin, &defaults.signin)
        {
            return false;
        }
        let resource_default = same(resource, default_resource);
        let caller_default = same(&current.dashboard, &defaults.dashboard);
        let project_default = !probe_project || same(&current.vserver, &defaults.vserver);
        let token_default = same(&current.token, &defaults.token);
        let auth_default =
            self.auth_kind() != AuthKind::IamUser || self.uses_default_auth_endpoints();
        #[cfg(not(any(test, feature = "test-support")))]
        {
            resource_default && caller_default && project_default && token_default && auth_default
        }
        #[cfg(any(test, feature = "test-support"))]
        {
            if !cfg!(debug_assertions) {
                return resource_default
                    && caller_default
                    && project_default
                    && token_default
                    && auth_default;
            }
            if self.explicit_auth_override
                || current
                    .signin
                    .as_ref()
                    .is_some_and(Base::is_explicit_override)
                || current
                    .token
                    .as_ref()
                    .is_some_and(Base::is_explicit_override)
            {
                return false;
            }
            if self.endpoint_overrides_used
                && matches!(
                    self.auth_kind(),
                    AuthKind::IamUser | AuthKind::ServiceAccount
                )
                && !self.auth_fixture_registered
            {
                return false;
            }
            if resource_default
                && caller_default
                && project_default
                && token_default
                && auth_default
            {
                return true;
            }
            use crate::testing::Product;
            let resource_product = match product {
                "vserver" => Product::Vserver,
                "glb" | "global_load_balancer" => Product::GlobalLoadBalancer,
                "vlb" => Product::Vlb,
                "vnetwork" => Product::Vnetwork,
                "dns" => Product::Dns,
                "container_registry" => Product::ContainerRegistry,
                "portal" => Product::Portal,
                "dashboard" => Product::Dashboard,
                "billing" => Product::Billing,
                "monitor" => Product::Monitor,
                "iam" => Product::Iam,
                "storage" => Product::Storage,
                "cdn" => Product::Cdn,
                "vks" => Product::Vks,
                "vserver_backup" => Product::VserverBackup,
                "backup_center" => Product::BackupCenter,
                "database" => Product::Database,
                _ => return false,
            };
            (resource_default || self.is_locked_write_fixture(resource_product))
                && (caller_default || self.is_locked_write_fixture(Product::Dashboard))
                && (token_default || self.is_locked_write_fixture(Product::Dashboard))
                && (project_default || self.is_locked_write_fixture(Product::Vserver))
        }
    }

    pub(crate) fn locked_delete_endpoints_allowed(&self) -> bool {
        #[cfg(not(any(test, feature = "test-support")))]
        {
            !self.endpoint_overrides_used
        }
        #[cfg(any(test, feature = "test-support"))]
        {
            if !self.endpoint_overrides_used {
                return true;
            }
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
            overrides.iter().all(|(endpoint, product)| {
                !endpoint.as_ref().is_some_and(Base::is_explicit_override)
                    || product.is_some_and(|product| self.is_locked_write_fixture(product))
            })
        }
    }
}

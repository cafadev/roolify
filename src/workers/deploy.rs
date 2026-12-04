use loco_rs::prelude::*;
use serde::{Deserialize, Serialize};

use crate::deploy::{self, Deps};

pub struct DeployWorker {
    pub ctx: AppContext,
}

#[derive(Deserialize, Debug, Serialize)]
pub struct DeployArgs {
    #[serde(default)]
    pub deployment_id: i64,
    /// Set for an App deploy; then `deployment_id` is unused.
    #[serde(default)]
    pub group_deployment_id: Option<i64>,
}

#[async_trait]
impl BackgroundWorker<DeployArgs> for DeployWorker {
    fn build(ctx: &AppContext) -> Self {
        Self { ctx: ctx.clone() }
    }

    /// Always Ok: a deploy records its own failure, and the queue must not
    /// retry it behind the admin's back.
    async fn perform(&self, args: DeployArgs) -> Result<()> {
        let res = match Deps::from_ctx(&self.ctx) {
            Ok(deps) => match args.group_deployment_id {
                Some(g) => deploy::run_group(&deps, g).await,
                None => deploy::run(&deps, args.deployment_id).await,
            },
            Err(e) => Err(e),
        };
        if let Err(e) = res {
            tracing::error!(deployment_id = args.deployment_id, error = %e, "deploy crashed");
            let _ = deploy::mark_failed(&self.ctx.db, args.deployment_id, &e.to_string()).await;
        }
        Ok(())
    }
}

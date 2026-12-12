//! A data copy from another platform's container, queued after its
//! database deploys or from the Migration page (see [`crate::migrate`]).

use loco_rs::prelude::*;
use serde::{Deserialize, Serialize};

pub struct CopyWorker {
    pub ctx: AppContext,
}

#[derive(Deserialize, Debug, Serialize)]
pub struct CopyArgs {
    pub app_id: i64,
    /// Also take a failed copy (the page's Try again).
    #[serde(default)]
    pub retry: bool,
}

#[async_trait]
impl BackgroundWorker<CopyArgs> for CopyWorker {
    fn build(ctx: &AppContext) -> Self {
        Self { ctx: ctx.clone() }
    }

    /// Always Ok: the copy records its own failure, and the queue must not
    /// run a restore again behind the Admin's back.
    async fn perform(&self, args: CopyArgs) -> Result<()> {
        if let Err(e) = crate::migrate::copy(&self.ctx, args.app_id, args.retry).await {
            tracing::error!(app_id = args.app_id, error = %e, "migration copy crashed");
        }
        Ok(())
    }
}

pub use super::_entities::deployments::{ActiveModel, Entity, Model};
use sea_orm::entity::prelude::*;
pub type Deployments = Entity;

#[async_trait::async_trait]
impl ActiveModelBehavior for ActiveModel {
    async fn before_save<C>(self, _db: &C, insert: bool) -> std::result::Result<Self, DbErr>
    where
        C: ConnectionTrait,
    {
        if !insert && self.updated_at.is_unchanged() {
            let mut this = self;
            this.updated_at = sea_orm::ActiveValue::Set(chrono::Utc::now().into());
            Ok(this)
        } else {
            Ok(self)
        }
    }
}

impl Model {
    /// Whether a member may cancel it now: queued, or a Git deploy still
    /// cloning or building. Past the build it runs to its end; a rollback
    /// undoes it. A job run is never cancelled: it may be half done.
    #[must_use]
    pub fn cancellable(&self) -> bool {
        if matches!(self.source.as_str(), "schedule" | "manual") {
            return false;
        }
        match Status::parse(&self.status) {
            Some(Status::Queued) => true,
            Some(Status::Running) => {
                self.source == "git"
                    && matches!(
                        self.step.as_deref().and_then(Step::parse),
                        None | Some(Step::Clone | Step::Build)
                    )
            }
            _ => false,
        }
    }
}

// implement your write-oriented logic here
impl ActiveModel {}

// implement your custom finders, selectors oriented logic here
impl Entity {}

/// Where a deployment stands. Stored as lower-case text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Queued,
    Running,
    Succeeded,
    Failed,
    /// Never ran: a push that changed nothing under the watch paths, or a
    /// job run not started because the job's previous run was still going.
    Skipped,
    /// Stopped by a member: while queued, or during its clone or build.
    Cancelled,
}

/// The step a deployment is on, or failed at. Stored as lower-case text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Step {
    Clone,
    Build,
    Pull,
    /// Jobs that use this deployment's image run to completion.
    Job,
    Start,
    Health,
    Switch,
    Cleanup,
}

impl Status {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Running => "running",
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
            Self::Skipped => "skipped",
            Self::Cancelled => "cancelled",
        }
    }

    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        [
            Self::Queued,
            Self::Running,
            Self::Succeeded,
            Self::Failed,
            Self::Skipped,
            Self::Cancelled,
        ]
        .into_iter()
        .find(|v| v.as_str() == s)
    }

    #[must_use]
    pub const fn is_finished(self) -> bool {
        matches!(
            self,
            Self::Succeeded | Self::Failed | Self::Skipped | Self::Cancelled
        )
    }
}

impl Step {
    /// Every step any deploy can take.
    pub const ALL: [Self; 8] = [
        Self::Clone,
        Self::Build,
        Self::Pull,
        Self::Job,
        Self::Start,
        Self::Health,
        Self::Switch,
        Self::Cleanup,
    ];

    /// The steps a deployment of `source` walks, in order.
    #[must_use]
    pub fn for_source(source: &str) -> &'static [Self] {
        match source {
            "git" => &[
                Self::Clone,
                Self::Build,
                Self::Start,
                Self::Health,
                Self::Switch,
                Self::Cleanup,
            ],
            "rollback" | "dependent" => &[Self::Start, Self::Health, Self::Switch, Self::Cleanup],
            "compose" => &[Self::Start, Self::Health, Self::Switch],
            // A job run on its own, by its schedule or from the panel.
            "schedule" | "manual" => &[Self::Job],
            _ => &[
                Self::Pull,
                Self::Start,
                Self::Health,
                Self::Switch,
                Self::Cleanup,
            ],
        }
    }

    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|v| v.as_str() == s)
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Clone => "Clone",
            Self::Build => "Build",
            Self::Pull => "Pull",
            Self::Job => "Job",
            Self::Start => "Start",
            Self::Health => "Health",
            Self::Switch => "Switch",
            Self::Cleanup => "Cleanup",
        }
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Clone => "clone",
            Self::Build => "build",
            Self::Pull => "pull",
            Self::Job => "job",
            Self::Start => "start",
            Self::Health => "health",
            Self::Switch => "switch",
            Self::Cleanup => "cleanup",
        }
    }
}

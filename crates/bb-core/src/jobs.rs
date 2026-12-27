use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::fmt;
use uuid::Uuid;

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct JobId(String);

impl JobId {
    pub fn new() -> Self {
        Self(Uuid::new_v4().to_string())
    }

    pub fn from_raw(id: impl Into<String>) -> Result<Self> {
        let id = id.into();
        ensure!(!id.trim().is_empty(), "Job id cannot be empty");
        Ok(Self(id))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl Default for JobId {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Display for JobId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl AsRef<str> for JobId {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl From<JobId> for String {
    fn from(id: JobId) -> Self {
        id.0
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct LeaseToken(String);

impl LeaseToken {
    pub fn new() -> Self {
        Self(Uuid::new_v4().to_string())
    }

    pub fn from_raw(token: impl Into<String>) -> Result<Self> {
        let token = token.into();
        ensure!(!token.trim().is_empty(), "Lease token cannot be empty");
        Ok(Self(token))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl Default for LeaseToken {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Display for LeaseToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl AsRef<str> for LeaseToken {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JobLease {
    pub job_id: JobId,
    pub lease_token: LeaseToken,
    pub lease_expires_at: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum JobKind {
    Review,
    Check,
    Fix,
    Agent,
}

impl JobKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Review => "review",
            Self::Check => "check",
            Self::Fix => "fix",
            Self::Agent => "agent",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "review" => Some(Self::Review),
            "check" => Some(Self::Check),
            "fix" => Some(Self::Fix),
            "agent" => Some(Self::Agent),
            _ => None,
        }
    }
}

impl fmt::Display for JobKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum JobState {
    Queued,
    Running,
    Succeeded,
    Failed,
    Cancelled,
    TimedOut,
}

impl JobState {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Running => "running",
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::TimedOut => "timed-out",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "queued" => Some(Self::Queued),
            "running" => Some(Self::Running),
            "succeeded" => Some(Self::Succeeded),
            "failed" => Some(Self::Failed),
            "cancelled" => Some(Self::Cancelled),
            "timed-out" => Some(Self::TimedOut),
            _ => None,
        }
    }

    pub const fn is_open(self) -> bool {
        matches!(self, Self::Queued | Self::Running)
    }

    pub const fn is_terminal(self) -> bool {
        !self.is_open()
    }
}

impl fmt::Display for JobState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JobTimestamps {
    pub queued_at: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub started_at: Option<u64>,
    pub updated_at: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<u64>,
    pub lease_expires_at: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cancel_requested_at: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cancel_confirmed_at: Option<u64>,
}

impl JobTimestamps {
    // Shared lifecycle API reserved for upcoming check/fix/agent runners (docs/ideas/idea_background_jobs.md).
    #[allow(dead_code)]
    pub fn duration_ms(&self) -> Option<u64> {
        self.finished_at
            .map(|end| end.saturating_sub(self.started_at.unwrap_or(self.queued_at)))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LogRef {
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

impl LogRef {
    // Shared log-reference constructor reserved for upcoming check/fix/agent runners (docs/ideas/idea_background_jobs.md).
    #[allow(dead_code)]
    pub fn new(path: impl Into<String>, label: Option<String>) -> Result<Self> {
        let path = path.into();
        ensure!(!path.trim().is_empty(), "Log path cannot be empty");
        let label = label.filter(|value| !value.trim().is_empty());
        Ok(Self { path, label })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ProgressEventKind {
    Queued,
    Started,
    Phase,
    Progress,
    LeaseRenewed,
    CancelRequested,
    CancelConfirmed,
    Succeeded,
    Failed,
    TimedOut,
}

impl ProgressEventKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Started => "started",
            Self::Phase => "phase",
            Self::Progress => "progress",
            Self::LeaseRenewed => "lease-renewed",
            Self::CancelRequested => "cancel-requested",
            Self::CancelConfirmed => "cancel-confirmed",
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
            Self::TimedOut => "timed-out",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "queued" => Some(Self::Queued),
            "started" => Some(Self::Started),
            "phase" => Some(Self::Phase),
            "progress" => Some(Self::Progress),
            "lease-renewed" => Some(Self::LeaseRenewed),
            "cancel-requested" => Some(Self::CancelRequested),
            "cancel-confirmed" => Some(Self::CancelConfirmed),
            "succeeded" => Some(Self::Succeeded),
            "failed" => Some(Self::Failed),
            "timed-out" => Some(Self::TimedOut),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JobEvent {
    pub seq: i64,
    pub job_id: JobId,
    pub kind: ProgressEventKind,
    pub timestamp: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub phase: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JobRecord {
    pub id: JobId,
    pub kind: JobKind,
    pub scope_key: String,
    pub target_key: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub comparison_id: Option<i64>,
    pub state: JobState,
    pub owns_slot: bool,
    pub phase: String,
    pub lease_token: LeaseToken,
    pub timestamps: JobTimestamps,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub log: Option<LogRef>,
}

// Shared job inspection helpers reserved for upcoming check/fix/agent runners (docs/ideas/idea_background_jobs.md).
#[allow(dead_code)]
impl JobRecord {
    pub fn is_active(&self, now: u64) -> bool {
        self.owns_slot
            && self.state.is_open()
            && self.timestamps.cancel_requested_at.is_none()
            && self.timestamps.lease_expires_at >= now
    }

    pub fn is_cancel_requested(&self) -> bool {
        self.timestamps.cancel_requested_at.is_some()
    }

    pub fn is_cancel_confirmed(&self) -> bool {
        self.state == JobState::Cancelled && self.timestamps.cancel_confirmed_at.is_some()
    }

    pub fn is_cancelling(&self) -> bool {
        self.is_cancel_requested() && !self.is_cancel_confirmed() && self.state.is_open()
    }

    pub fn lease(&self) -> JobLease {
        JobLease {
            job_id: self.id.clone(),
            lease_token: self.lease_token.clone(),
            lease_expires_at: self.timestamps.lease_expires_at,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LeaseStatus {
    Active,
    CancelRequested,
    TimedOut,
    Lost(Option<JobState>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CancelResult {
    pub job_id: JobId,
    pub target_key: String,
    pub requested_at: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JobSpec {
    pub kind: JobKind,
    pub scope_key: String,
    pub target_key: String,
    pub comparison_id: Option<i64>,
    pub initial_phase: String,
    pub lease_ttl_ms: u64,
    pub log: Option<LogRef>,
}

impl JobSpec {
    pub fn review(
        scope_key: impl Into<String>,
        comparison_id: i64,
        reviewer: impl Into<String>,
        lease_ttl_ms: u64,
    ) -> Self {
        Self {
            kind: JobKind::Review,
            scope_key: scope_key.into(),
            target_key: reviewer.into(),
            comparison_id: Some(comparison_id),
            initial_phase: "Queued".into(),
            lease_ttl_ms,
            log: None,
        }
    }

    // Shared check/builder constructors reserved for upcoming check runners (docs/ideas/idea_background_jobs.md).
    #[allow(dead_code)]
    pub fn check(
        scope_key: impl Into<String>,
        check_name: impl Into<String>,
        lease_ttl_ms: u64,
    ) -> Self {
        Self {
            kind: JobKind::Check,
            scope_key: scope_key.into(),
            target_key: check_name.into(),
            comparison_id: None,
            initial_phase: "Queued".into(),
            lease_ttl_ms,
            log: None,
        }
    }

    #[allow(dead_code)]
    pub fn with_log(mut self, log: LogRef) -> Self {
        self.log = Some(log);
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn job_id_lease_token_and_log_ref_reject_invalid_values() {
        assert!(JobId::from_raw("").is_err());
        assert!(JobId::from_raw("   ").is_err());
        assert!(LeaseToken::from_raw("").is_err());
        assert!(LogRef::new("", None).is_err());
        assert!(LogRef::new("  ", Some("stderr".into())).is_err());

        let log = LogRef::new("/tmp/job.log", Some("  ".into())).unwrap();
        assert_eq!(log.path, "/tmp/job.log");
        assert_eq!(log.label, None);
    }

    #[test]
    fn timestamps_and_cancellation_predicates_distinguish_requested_vs_confirmed() {
        let mut record = JobRecord {
            id: JobId::from_raw("j1").unwrap(),
            kind: JobKind::Check,
            scope_key: "/repo".into(),
            target_key: "test".into(),
            comparison_id: None,
            state: JobState::Running,
            owns_slot: true,
            phase: "Running".into(),
            lease_token: LeaseToken::from_raw("l1").unwrap(),
            timestamps: JobTimestamps {
                queued_at: 100,
                started_at: Some(150),
                updated_at: 150,
                finished_at: None,
                lease_expires_at: 500,
                cancel_requested_at: None,
                cancel_confirmed_at: None,
            },
            error: None,
            log: None,
        };
        assert!(record.is_active(200));
        assert!(!record.is_active(501));
        assert!(!record.is_cancel_requested());
        assert!(!record.is_cancelling());
        assert!(!record.is_cancel_confirmed());

        // Cancel requested: no longer active, cancelling = true, confirmed = false
        record.owns_slot = false;
        record.timestamps.cancel_requested_at = Some(250);
        assert!(!record.is_active(250));
        assert!(record.is_cancel_requested());
        assert!(record.is_cancelling());
        assert!(!record.is_cancel_confirmed());

        // Cancel confirmed: terminal Cancelled, confirmed = true, duration computed from started_at
        record.state = JobState::Cancelled;
        record.timestamps.cancel_confirmed_at = Some(300);
        record.timestamps.finished_at = Some(300);
        assert!(record.is_cancel_requested());
        assert!(!record.is_cancelling());
        assert!(record.is_cancel_confirmed());
        assert_eq!(record.timestamps.duration_ms(), Some(150));
    }
}

use serde::Serialize;
use std::fmt;

/// Machine-readable error codes emitted by `bb --json` on actionable failures.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    NotGitRepo,
    NotAWorktree,
    AmbiguousWorktree,
    MainWorktree,
    LockedWorktree,
    PrunableWorktree,
    DirtyWorktree,
    DirtyMainWorktree,
    DetachedWorktree,
    DestinationExists,
    InvalidBranch,
    RemoteBranchNotFound,
    AmbiguousRemote,
    UnmergedBranch,
    SameBranch,
    NoMainBranch,
    MainNotCheckedOut,
    MergeInProgress,
    MergeConflict,
    MergeFailed,
    SymlinkEscape,
    InvalidDate,
    InvalidTitle,
    InvalidAdr,
    AdrNotFound,
    AmbiguousAdrId,
    AdrExists,
    InvalidAdrDir,
    SymlinkAdrDir,
    SymlinkAdrFile,
}

impl ErrorCode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NotGitRepo => "not_git_repo",
            Self::NotAWorktree => "not_a_worktree",
            Self::AmbiguousWorktree => "ambiguous_worktree",
            Self::MainWorktree => "main_worktree",
            Self::LockedWorktree => "locked_worktree",
            Self::PrunableWorktree => "prunable_worktree",
            Self::DirtyWorktree => "dirty_worktree",
            Self::DirtyMainWorktree => "dirty_main_worktree",
            Self::DetachedWorktree => "detached_worktree",
            Self::DestinationExists => "destination_exists",
            Self::InvalidBranch => "invalid_branch",
            Self::RemoteBranchNotFound => "remote_branch_not_found",
            Self::AmbiguousRemote => "ambiguous_remote",
            Self::UnmergedBranch => "unmerged_branch",
            Self::SameBranch => "same_branch",
            Self::NoMainBranch => "no_main_branch",
            Self::MainNotCheckedOut => "main_not_checked_out",
            Self::MergeInProgress => "merge_in_progress",
            Self::MergeConflict => "merge_conflict",
            Self::MergeFailed => "merge_failed",
            Self::SymlinkEscape => "symlink_escape",
            Self::InvalidDate => "invalid_date",
            Self::InvalidTitle => "invalid_title",
            Self::InvalidAdr => "invalid_adr",
            Self::AdrNotFound => "adr_not_found",
            Self::AmbiguousAdrId => "ambiguous_adr_id",
            Self::AdrExists => "adr_exists",
            Self::InvalidAdrDir => "invalid_adr_dir",
            Self::SymlinkAdrDir => "symlink_adr_dir",
            Self::SymlinkAdrFile => "symlink_adr_file",
        }
    }
}

impl fmt::Display for ErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Structured user-facing error carrying a stable machine-readable [`ErrorCode`].
#[derive(Debug)]
pub struct CodedError {
    pub code: ErrorCode,
    pub message: String,
}

impl CodedError {
    pub fn err(code: ErrorCode, message: impl Into<String>) -> anyhow::Error {
        anyhow::Error::new(Self {
            code,
            message: message.into(),
        })
    }

    pub fn code_str(&self) -> &'static str {
        self.code.as_str()
    }
}

impl fmt::Display for CodedError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for CodedError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_code_serialization_matches_as_str() {
        let all = [
            ErrorCode::NotGitRepo,
            ErrorCode::NotAWorktree,
            ErrorCode::AmbiguousWorktree,
            ErrorCode::MainWorktree,
            ErrorCode::LockedWorktree,
            ErrorCode::PrunableWorktree,
            ErrorCode::DirtyWorktree,
            ErrorCode::DirtyMainWorktree,
            ErrorCode::DetachedWorktree,
            ErrorCode::DestinationExists,
            ErrorCode::InvalidBranch,
            ErrorCode::RemoteBranchNotFound,
            ErrorCode::AmbiguousRemote,
            ErrorCode::UnmergedBranch,
            ErrorCode::SameBranch,
            ErrorCode::NoMainBranch,
            ErrorCode::MainNotCheckedOut,
            ErrorCode::MergeInProgress,
            ErrorCode::MergeConflict,
            ErrorCode::MergeFailed,
            ErrorCode::SymlinkEscape,
            ErrorCode::InvalidDate,
            ErrorCode::InvalidTitle,
            ErrorCode::InvalidAdr,
            ErrorCode::AdrNotFound,
            ErrorCode::AmbiguousAdrId,
            ErrorCode::AdrExists,
            ErrorCode::InvalidAdrDir,
            ErrorCode::SymlinkAdrDir,
            ErrorCode::SymlinkAdrFile,
        ];
        for code in all {
            assert_eq!(serde_json::to_value(code).unwrap(), code.as_str());
        }
    }

    #[test]
    fn coded_error_downcasts_from_anyhow() {
        let err = CodedError::err(ErrorCode::DirtyWorktree, "dirty");
        let coded = err.downcast_ref::<CodedError>().expect("CodedError");
        assert_eq!(coded.code, ErrorCode::DirtyWorktree);
        assert_eq!(coded.code_str(), "dirty_worktree");
        assert_eq!(coded.to_string(), "dirty");
    }
}

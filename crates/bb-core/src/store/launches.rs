use super::Db;
use crate::domain::now;
use anyhow::{Result, ensure};
use rusqlite::{Connection, params};
use uuid::Uuid;

const TICKET_LIFETIME: u64 = 60_000;
const MESSAGE_LIFETIME: u64 = 120_000;

// A one-use ticket ties a host launch to this machine's DB and comparison.
// Until the child acknowledges it, an ambiguous receipt blocks another attempt.
pub fn ticket(scope: &str, kind: &str) -> Result<String> {
    let db = Db::open()?;
    let conn = db.conn()?;
    ticket_on(&conn, scope, kind, now())
}

pub(crate) fn ticket_on(db: &Connection, scope: &str, kind: &str, time: u64) -> Result<String> {
    let token = Uuid::new_v4().to_string();
    let count = db.execute(
        "INSERT INTO ui_launches VALUES(?,?,?,'Starting',?)
         ON CONFLICT(scope,kind) DO UPDATE SET token=excluded.token,message='Starting',expires=excluded.expires
         WHERE ui_launches.expires<=? OR ui_launches.message!='Starting'",
        params![scope, kind, token, i64::try_from(time + TICKET_LIFETIME)?, i64::try_from(time)?],
    )?;
    ensure!(
        count == 1,
        "Awaiting child confirmation · check terminal and jobs"
    );
    Ok(token)
}

pub fn start_review(db: &Db, token: &str, scope: &str) -> Result<()> {
    started(&*db.conn()?, token, scope, "review")
}

pub(crate) fn started(db: &Connection, token: &str, scope: &str, kind: &str) -> Result<()> {
    let time = now();
    let count = db.execute(
        "UPDATE ui_launches SET message='Running',expires=?
         WHERE token=? AND scope=? AND kind=? AND message='Starting' AND expires>?",
        params![
            i64::try_from(time + TICKET_LIFETIME)?,
            token,
            scope,
            kind,
            i64::try_from(time)?
        ],
    )?;
    ensure!(count == 1, "Invalid or expired launch. Refresh and retry.");
    Ok(())
}

pub fn finish(token: &str, message: &str) -> Result<()> {
    let db = Db::open()?;
    let conn = db.conn()?;
    finish_on(&conn, token, message, now())
}

pub(crate) fn finish_on(db: &Connection, token: &str, message: &str, time: u64) -> Result<()> {
    db.execute(
        "UPDATE ui_launches SET message=?,expires=? WHERE token=?",
        params![
            super::truncate_message(message),
            i64::try_from(time + MESSAGE_LIFETIME)?,
            token
        ],
    )?;
    Ok(())
}

pub fn messages(
    db: &Connection,
    scope: &str,
    time: u64,
) -> Result<std::collections::HashMap<String, String>> {
    let mut query =
        db.prepare_cached("SELECT kind,message FROM ui_launches WHERE scope=? AND expires>?")?;
    Ok(query
        .query_map(params![scope, i64::try_from(time)?], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })?
        .collect::<rusqlite::Result<_>>()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ticket_on_blocks_duplicate_unexpired_starting_ticket() -> Result<()> {
        let db = Db::in_memory()?;
        let conn = db.conn()?;
        let t0 = 1_000_000;
        let _tok = ticket_on(&conn, "scope-a", "review", t0)?;
        let err = ticket_on(&conn, "scope-a", "review", t0 + 1_000)
            .expect_err("duplicate unexpired Starting ticket should fail");
        assert_eq!(
            err.to_string(),
            "Awaiting child confirmation · check terminal and jobs"
        );
        Ok(())
    }

    #[test]
    fn ticket_on_allows_takeover_when_starting_expired() -> Result<()> {
        let db = Db::in_memory()?;
        let conn = db.conn()?;
        let t0 = 1_000_000;
        let first = ticket_on(&conn, "scope-a", "review", t0)?;
        let second = ticket_on(&conn, "scope-a", "review", t0 + TICKET_LIFETIME)?;
        assert_ne!(first, second);
        Ok(())
    }

    #[test]
    fn ticket_on_allows_takeover_when_message_is_not_starting() -> Result<()> {
        let db = Db::in_memory()?;
        let conn = db.conn()?;
        let t0 = now();
        let first = ticket_on(&conn, "scope-a", "review", t0)?;
        started(&conn, &first, "scope-a", "review")?;
        let second = ticket_on(&conn, "scope-a", "review", t0 + 100)?;
        assert_ne!(first, second);
        Ok(())
    }

    #[test]
    fn ticket_on_isolates_by_scope_and_kind() -> Result<()> {
        let db = Db::in_memory()?;
        let conn = db.conn()?;
        let t0 = 1_000_000;
        let a = ticket_on(&conn, "scope-a", "review", t0)?;
        let b = ticket_on(&conn, "scope-a", "fix", t0)?;
        let c = ticket_on(&conn, "scope-b", "review", t0)?;
        assert_ne!(a, b);
        assert_ne!(a, c);
        Ok(())
    }

    #[test]
    fn started_transitions_to_running_and_rejects_invalid_cases() -> Result<()> {
        let db = Db::in_memory()?;
        let conn = db.conn()?;
        let t0 = now();
        let tok = ticket_on(&conn, "scope-a", "review", t0)?;

        for (t, s, k) in [
            ("wrong-token", "scope-a", "review"),
            (tok.as_str(), "scope-b", "review"),
            (tok.as_str(), "scope-a", "fix"),
        ] {
            let err = started(&conn, t, s, k).expect_err("invalid started should fail");
            assert_eq!(
                err.to_string(),
                "Invalid or expired launch. Refresh and retry."
            );
        }

        started(&conn, &tok, "scope-a", "review")?;
        assert_eq!(
            messages(&conn, "scope-a", t0)?
                .get("review")
                .map(String::as_str),
            Some("Running")
        );

        let replay =
            started(&conn, &tok, "scope-a", "review").expect_err("double-start replay should fail");
        assert_eq!(
            replay.to_string(),
            "Invalid or expired launch. Refresh and retry."
        );

        let expired_tok = ticket_on(&conn, "scope-c", "review", 1)?;
        let expired = started(&conn, &expired_tok, "scope-c", "review")
            .expect_err("expired ticket should fail");
        assert_eq!(
            expired.to_string(),
            "Invalid or expired launch. Refresh and retry."
        );
        Ok(())
    }

    #[test]
    fn finish_on_truncates_over_500_char_utf8_message_safely() -> Result<()> {
        let db = Db::in_memory()?;
        let conn = db.conn()?;
        let t0 = 1_000_000;
        let tok = ticket_on(&conn, "scope-a", "review", t0)?;
        let long_msg = "é".repeat(520);
        finish_on(&conn, &tok, &long_msg, t0)?;
        let msgs = messages(&conn, "scope-a", t0)?;
        let stored = msgs.get("review").expect("message should exist");
        assert_eq!(stored.chars().count(), 500);
        assert_eq!(stored, &"é".repeat(500));
        Ok(())
    }

    #[test]
    fn finish_on_ignores_unknown_token() -> Result<()> {
        let db = Db::in_memory()?;
        let conn = db.conn()?;
        finish_on(&conn, "no-such-token", "done", 1_000_000)?;
        assert!(messages(&conn, "scope-a", 1_000_000)?.is_empty());
        Ok(())
    }

    #[test]
    fn messages_returns_only_unexpired_rows_for_matching_scope() -> Result<()> {
        let db = Db::in_memory()?;
        let conn = db.conn()?;
        let _active = ticket_on(&conn, "scope-a", "review", 100_000)?;
        let _expired = ticket_on(&conn, "scope-a", "fix", 10_000)?;
        let _other = ticket_on(&conn, "scope-b", "review", 100_000)?;
        let msgs = messages(&conn, "scope-a", 100_000)?;
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs.get("review").map(String::as_str), Some("Starting"));
        Ok(())
    }
}

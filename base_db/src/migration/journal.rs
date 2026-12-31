//! Opt-in journal for callers holding an exclusive MySQL connection.
//! Do not mix with the legacy name-only runner.
use super::now_ms;
use crate::sqlx::{self, MySqlConnection};

pub const CREATE: &str = "CREATE TABLE _base_db_migrations (
version BIGINT PRIMARY KEY, name VARCHAR(255) NOT NULL, applied_at_ms BIGINT NOT NULL,
kind VARCHAR(16) NOT NULL, checksum BINARY(32) NOT NULL, status VARCHAR(16) NOT NULL,
started_at_ms BIGINT NOT NULL, progress BIGINT NOT NULL, error_code VARCHAR(64)
) ENGINE=InnoDB";

#[derive(Debug, sqlx::FromRow)]
pub struct Record {
    pub version: i64,
    pub name: String,
    pub kind: String,
    pub checksum: Vec<u8>,
    pub status: String,
    pub progress: i64,
    pub applied_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub version: i64,
    pub name: &'static str,
    pub snapshot: bool,
    pub checksum: [u8; 32],
}
impl Entry {
    fn kind(&self) -> &'static str {
        if self.snapshot {
            "snapshot"
        } else {
            "step"
        }
    }
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum Conflict {
    #[error("invalid migration history")]
    Invalid,
    #[error("schema ahead of target")]
    Ahead,
    #[error("missing migration {0}")]
    Missing(i64),
}

/// Check all pending steps before any write. Returns the index of the first
/// unfinished increment. An unfinished snapshot must be resumed first.
pub fn pending(
    rows: &[Record],
    snapshots: &[Entry],
    steps: &[Entry],
    target: i64,
) -> Result<usize, Conflict> {
    let first = rows.first().ok_or(Conflict::Invalid)?;
    if rows.last().is_some_and(|r| r.version > target) {
        return Err(Conflict::Ahead);
    }
    let origin = snapshots
        .iter()
        .find(|s| s.snapshot && s.version == first.version)
        .ok_or(Conflict::Invalid)?;
    if first.version <= 0 || steps.windows(2).any(|w| w[0].version >= w[1].version) {
        return Err(Conflict::Invalid);
    }
    let start = steps.partition_point(|s| s.version <= first.version);
    let path = &steps[start..];
    let mut v = first.version;
    for step in path {
        if step.snapshot || v.checked_add(1) != Some(step.version) || step.version > target {
            return Err(Conflict::Missing(v.saturating_add(1)));
        }
        v = step.version;
    }
    if v != target {
        return Err(Conflict::Missing(v.saturating_add(1)));
    }
    let mut next = start;
    for (i, row) in rows.iter().enumerate() {
        let e = if i == 0 {
            origin
        } else {
            path.get(i - 1).ok_or(Conflict::Invalid)?
        };
        if row.version != e.version
            || row.name != e.name
            || row.kind != e.kind()
            || row.checksum != e.checksum
            || row.progress < 0
        {
            return Err(Conflict::Invalid);
        }
        match row.status.as_str() {
            "done" if row.applied_at_ms > 0 => next = start + i,
            "running" | "failed" if row.applied_at_ms == 0 && i + 1 == rows.len() => {}
            _ => return Err(Conflict::Invalid),
        }
    }
    Ok(next)
}

pub async fn read(conn: &mut MySqlConnection) -> Result<Vec<Record>, sqlx::Error> {
    sqlx::query_as("SELECT version,name,kind,checksum,status,progress,applied_at_ms FROM _base_db_migrations ORDER BY version").fetch_all(conn).await
}

pub async fn begin(conn: &mut MySqlConnection, e: &Entry) -> Result<(), sqlx::Error> {
    sqlx::query("INSERT INTO _base_db_migrations(version,name,kind,checksum,status,started_at_ms,applied_at_ms,progress) VALUES (?,?,?,?,'running',?,0,0)")
        .bind(e.version).bind(e.name).bind(e.kind()).bind(e.checksum.as_slice()).bind(now_ms()).execute(conn).await?;
    Ok(())
}

pub enum Update {
    Progress(i64),
    Failed(&'static str),
    Done,
}

pub async fn advance(
    conn: &mut MySqlConnection,
    e: &Entry,
    expected: i64,
    update: Update,
) -> Result<(), sqlx::Error> {
    let (status, progress, error, applied) = match update {
        Update::Progress(next) if next > expected => ("running", next, None, 0),
        Update::Progress(_) => {
            return Err(sqlx::Error::Protocol(
                "non-increasing migration progress".into(),
            ))
        }
        Update::Failed(code) => ("failed", expected, Some(code), 0),
        Update::Done => ("done", expected, None, now_ms()),
    };
    let n=sqlx::query("UPDATE _base_db_migrations SET status=?,progress=?,error_code=?,applied_at_ms=? WHERE version=? AND name=? AND checksum=? AND kind=? AND progress=? AND status IN ('running','failed') AND applied_at_ms=0")
        .bind(status).bind(progress).bind(error).bind(applied).bind(e.version).bind(e.name).bind(e.checksum.as_slice()).bind(e.kind()).bind(expected).execute(conn).await?.rows_affected();
    if n != 1 {
        return Err(sqlx::Error::RowNotFound);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn full_path_and_pending_tail() {
        let item = |v, snapshot| Entry {
            version: v,
            name: "test",
            snapshot,
            checksum: [v as u8; 32],
        };
        let origins = [item(1, true), item(2, true), item(4, true)];
        let steps = [item(2, false), item(3, false), item(4, false)];
        let record = |e: &Entry| Record {
            version: e.version,
            name: e.name.into(),
            kind: e.kind().into(),
            checksum: e.checksum.to_vec(),
            status: "done".into(),
            progress: 1,
            applied_at_ms: 1,
        };
        let plan = |rows: &[Record]| pending(rows, &origins, &steps, 4);
        let mut rows = vec![record(&origins[0])];
        assert_eq!(plan(&rows), Ok(0));
        assert_eq!(
            pending(&rows, &origins, &steps[..2], 4),
            Err(Conflict::Missing(4))
        );
        assert_eq!(plan(&[record(&origins[1])]), Ok(1));
        assert_eq!(plan(&[record(&origins[2])]), Ok(3));
        assert!(plan(&[record(&steps[2])]).is_err());
        rows.push(record(&steps[0]));
        assert_eq!(plan(&rows), Ok(1));
        rows[1].status = "failed".into();
        rows[1].applied_at_ms = 0;
        assert_eq!(plan(&rows), Ok(0));
        rows.push(record(&steps[1]));
        assert!(plan(&rows).is_err());
        rows.remove(1);
        assert!(plan(&rows).is_err());
        assert_eq!(plan(&[record(&item(5, true))]), Err(Conflict::Ahead));
    }
}

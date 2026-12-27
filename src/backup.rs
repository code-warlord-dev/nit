//! Резервные копии «Нити»: дневные снимки базы в настроенный каталог.
//!
//! После каждого успешного изменения базы (если задан `--backup-dir` или
//! `NIT_BACKUP_DIR`) снимается согласованный снимок через `VACUUM INTO`:
//! один файл `nit-YYYY-MM-DD.db` на локальный день, перезаписывается атомарно
//! (временный файл + rename), хранятся последние [`KEEP_SNAPSHOTS`] дневных
//! снимков.

use crate::error::Result;
use chrono::{DateTime, Local, NaiveDate};
use rusqlite::{Connection, params};
use std::fs;
use std::path::{Path, PathBuf};

/// Сколько дневных снимков хранить.
pub const KEEP_SNAPSHOTS: usize = 30;

const PREFIX: &str = "nit-";
const SUFFIX: &str = ".db";

/// Сделать дневной снимок базы `conn` в каталог `dir`.
///
/// Возвращает `Ok(None)`, если каталог недоступен: его нет, а родительский
/// каталог отсутствует (например, облако/диск ещё не подключены), или на его
/// месте файл. Каталог создаётся, только если его родитель уже существует.
pub fn daily_snapshot(
    conn: &Connection,
    dir: &Path,
    now: DateTime<Local>,
) -> Result<Option<PathBuf>> {
    if !ensure_dir(dir)? {
        return Ok(None);
    }

    let date = now.date_naive();
    let target = dir.join(snapshot_name(date));
    let tmp = dir.join(format!(
        ".{}.{}.tmp",
        snapshot_name(date),
        std::process::id()
    ));
    // VACUUM INTO не перезаписывает существующий файл; подчищаем хвост от
    // прерванного запуска.
    if tmp.exists() {
        let _ = fs::remove_file(&tmp);
    }
    if let Err(err) = conn.execute("VACUUM INTO ?1", params![tmp.to_string_lossy()]) {
        let _ = fs::remove_file(&tmp);
        return Err(err.into());
    }
    fs::rename(&tmp, &target)?;
    prune_snapshots(dir, KEEP_SNAPSHOTS)?;
    Ok(Some(target))
}

fn snapshot_name(date: NaiveDate) -> String {
    format!("{PREFIX}{}{SUFFIX}", date.format("%Y-%m-%d"))
}

fn ensure_dir(dir: &Path) -> Result<bool> {
    if dir.is_dir() {
        return Ok(true);
    }
    if dir.exists() {
        return Ok(false);
    }
    let parent_ok = match dir.parent() {
        None => false,
        Some(parent) => parent.as_os_str().is_empty() || parent.is_dir(),
    };
    if !parent_ok {
        return Ok(false);
    }
    fs::create_dir_all(dir)?;
    Ok(true)
}

/// Оставить в каталоге не больше `keep` последних дневных снимков
/// `nit-ГГГГ-ММ-ДД.db`. Возвращает число удалённых файлов.
pub fn prune_snapshots(dir: &Path, keep: usize) -> Result<usize> {
    let mut names: Vec<String> = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        if !entry.file_type()?.is_file() {
            continue;
        }
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if is_snapshot_name(&name) {
            names.push(name);
        }
    }
    // Имена в формате ISO-даты: лексикографический порядок совпадает с хронологическим.
    names.sort_unstable();
    names.reverse();
    let mut removed = 0;
    for name in names.into_iter().skip(keep) {
        match fs::remove_file(dir.join(name)) {
            Ok(()) => removed += 1,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(err.into()),
        }
    }
    Ok(removed)
}

fn is_snapshot_name(name: &str) -> bool {
    let Some(date) = name
        .strip_prefix(PREFIX)
        .and_then(|rest| rest.strip_suffix(SUFFIX))
    else {
        return false;
    };
    date.len() == 10 && NaiveDate::parse_from_str(date, "%Y-%m-%d").is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn day(y: i32, m: u32, d: u32) -> DateTime<Local> {
        Local.with_ymd_and_hms(y, m, d, 12, 0, 0).single().unwrap()
    }

    fn snapshot_files(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    fn conn_with_value(value: &str) -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE t (v TEXT NOT NULL);")
            .unwrap();
        conn.execute("INSERT INTO t (v) VALUES (?1)", [value])
            .unwrap();
        conn
    }

    #[test]
    fn creates_daily_snapshot_with_data() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("backups");
        let conn = conn_with_value("первая");

        let path = daily_snapshot(&conn, &dir, day(2026, 12, 27))
            .unwrap()
            .expect("снимок должен создаться");
        assert_eq!(path, dir.join("nit-2026-12-27.db"));
        assert!(path.is_file());
        assert_eq!(snapshot_files(&dir), vec!["nit-2026-12-27.db"]);

        let copy = Connection::open(&path).unwrap();
        let value: String = copy
            .query_row("SELECT v FROM t", [], |row| row.get(0))
            .unwrap();
        assert_eq!(value, "первая");
    }

    #[test]
    fn second_snapshot_same_day_is_replaced_with_fresh_data() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("backups");
        let conn = conn_with_value("первая");
        daily_snapshot(&conn, &dir, day(2026, 12, 27)).unwrap();

        conn.execute("INSERT INTO t (v) VALUES ('вторая');", [])
            .unwrap();
        let path = daily_snapshot(&conn, &dir, day(2026, 12, 27))
            .unwrap()
            .unwrap();
        assert_eq!(snapshot_files(&dir), vec!["nit-2026-12-27.db"]);

        let copy = Connection::open(&path).unwrap();
        let count: i64 = copy
            .query_row("SELECT COUNT(*) FROM t", [], |row| row.get(0))
            .unwrap();
        assert_eq!(count, 2);
    }

    #[test]
    fn creates_backup_dir_only_when_parent_exists() {
        let tmp = tempfile::tempdir().unwrap();
        let parent = tmp.path().join("MEGA");
        let dir = parent.join("nit");
        let conn = conn_with_value("x");

        // Родителя нет (облако не подключено) — каталог не создаём.
        assert!(
            daily_snapshot(&conn, &dir, day(2026, 12, 27))
                .unwrap()
                .is_none()
        );
        assert!(!parent.exists());
        assert!(!dir.exists());

        // Родитель появился — каталог бэкапов создаётся сам.
        fs::create_dir(&parent).unwrap();
        let path = daily_snapshot(&conn, &dir, day(2026, 12, 27))
            .unwrap()
            .expect("снимок должен создаться");
        assert_eq!(path.parent(), Some(dir.as_path()));
        assert!(path.is_file());
    }

    #[test]
    fn skips_when_backup_path_is_a_file() {
        let tmp = tempfile::tempdir().unwrap();
        let blocked = tmp.path().join("backups");
        fs::write(&blocked, "not a dir").unwrap();
        let conn = conn_with_value("x");

        assert!(
            daily_snapshot(&conn, &blocked, day(2026, 12, 27))
                .unwrap()
                .is_none()
        );
        assert_eq!(fs::read_to_string(&blocked).unwrap(), "not a dir");
    }

    #[test]
    fn snapshot_name_matches_only_valid_dates() {
        assert!(is_snapshot_name("nit-2026-12-27.db"));
        assert!(!is_snapshot_name("nit-2026-13-40.db"));
        assert!(!is_snapshot_name("nit-2026-12-27.db.tmp"));
        assert!(!is_snapshot_name(".nit-2026-12-27.db.123.tmp"));
        assert!(!is_snapshot_name("other.db"));
        assert!(!is_snapshot_name("nit-2026-12-27.sqlite"));
    }

    #[test]
    fn prunes_oldest_snapshots_and_keeps_other_files() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        // 35 дневных снимков подряд + посторонние файлы.
        let mut day_num = chrono::NaiveDate::from_ymd_opt(2026, 1, 1).unwrap();
        for _ in 0..35 {
            let name = snapshot_name(day_num);
            fs::write(dir.join(name), "x").unwrap();
            day_num = day_num.succ_opt().unwrap();
        }
        fs::write(dir.join("README.md"), "не трогаем").unwrap();
        fs::write(dir.join("nit-backup.db"), "не наш формат").unwrap();

        let removed = prune_snapshots(dir, KEEP_SNAPSHOTS).unwrap();
        assert_eq!(removed, 5);

        let remaining = snapshot_files(dir);
        assert!(remaining.contains(&"README.md".to_string()));
        assert!(remaining.contains(&"nit-backup.db".to_string()));
        let snapshots: Vec<&String> = remaining
            .iter()
            .filter(|name| is_snapshot_name(name))
            .collect();
        assert_eq!(snapshots.len(), KEEP_SNAPSHOTS);
        // Остались самые свежие: с 2026-01-06 (35 дней с 1 января по 4 февраля).
        assert!(!remaining.contains(&"nit-2026-01-05.db".to_string()));
        assert!(remaining.contains(&"nit-2026-01-06.db".to_string()));
        assert!(remaining.contains(&"nit-2026-02-04.db".to_string()));
    }
}

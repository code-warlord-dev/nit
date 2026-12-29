//! Резервные копии «Нити»: согласованные снимки базы в настроенный каталог.
//!
//! После каждого успешного изменения базы (если задан `--backup-dir` или
//! `NIT_BACKUP_DIR`) обновляется дневной снимок `nit-YYYY-MM-DD.db`. Перед
//! разрушающими операциями (`rm`, импорт, полное восстановление) снимается
//! дополнительный уникальный снимок `nit-YYYY-MM-DDTHH-MM-SS.db`, чтобы даже
//! удалённая в тот же день заметка осталась в истории. Снимки делаются через
//! `VACUUM INTO` во временный файл, затем `fsync` и атомарная замена; операции
//! с каталогом сериализуются блокировкой (`flock` на каталоге в Unix). Хранятся
//! последние [`KEEP_SNAPSHOTS`] снимков.

use crate::error::Result;
use chrono::{DateTime, Local, NaiveDate};
use rusqlite::{Connection, params};
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Сколько снимков (дневных и страховочных) хранить.
pub const KEEP_SNAPSHOTS: usize = 30;

const PREFIX: &str = "nit-";
const SUFFIX: &str = ".db";

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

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
    let _lock = lock_dir(dir)?;
    let name = snapshot_name(now.date_naive());
    let target = dir.join(&name);
    create_snapshot(conn, dir, &name)?;
    prune_snapshots(dir, KEEP_SNAPSHOTS)?;
    Ok(Some(target))
}

/// Сделать уникальный страховочный снимок перед разрушающей операцией.
/// В отличие от дневного снимка не перезаписывает более ранний снимок того же дня.
pub fn safety_snapshot(
    conn: &Connection,
    dir: &Path,
    now: DateTime<Local>,
) -> Result<Option<PathBuf>> {
    if !ensure_dir(dir)? {
        return Ok(None);
    }
    let _lock = lock_dir(dir)?;
    let stamp = now.format("%Y-%m-%dT%H-%M-%S").to_string();
    let mut name = format!("{PREFIX}{stamp}{SUFFIX}");
    let mut suffix = 2u32;
    while dir.join(&name).exists() {
        name = format!("{PREFIX}{stamp}-{suffix}{SUFFIX}");
        suffix += 1;
    }
    let target = dir.join(&name);
    create_snapshot(conn, dir, &name)?;
    prune_snapshots(dir, KEEP_SNAPSHOTS)?;
    Ok(Some(target))
}

fn create_snapshot(conn: &Connection, dir: &Path, name: &str) -> Result<()> {
    let target = dir.join(name);
    let unique = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp = dir.join(format!(".{name}.{}.{}.tmp", std::process::id(), unique));
    // VACUUM INTO не перезаписывает существующий файл; подчищаем хвост от
    // прерванного запуска.
    if tmp.exists() {
        let _ = fs::remove_file(&tmp);
    }
    if let Err(err) = conn.execute("VACUUM INTO ?1", params![tmp.to_string_lossy()]) {
        let _ = fs::remove_file(&tmp);
        return Err(err.into());
    }
    if let Err(err) = sync_file(&tmp) {
        let _ = fs::remove_file(&tmp);
        return Err(err.into());
    }
    replace_file(&tmp, &target)?;
    sync_dir(dir)?;
    Ok(())
}

fn sync_file(path: &Path) -> std::io::Result<()> {
    File::open(path)?.sync_all()
}

#[cfg(unix)]
fn sync_dir(path: &Path) -> std::io::Result<()> {
    File::open(path)?.sync_all()
}

#[cfg(not(unix))]
fn sync_dir(_path: &Path) -> std::io::Result<()> {
    Ok(())
}

#[cfg(windows)]
fn replace_file(tmp: &Path, target: &Path) -> std::io::Result<()> {
    match fs::rename(tmp, target) {
        Ok(()) => Ok(()),
        Err(err) if target.exists() => {
            fs::remove_file(target)?;
            fs::rename(tmp, target).map_err(|_| err)
        }
        Err(err) => Err(err),
    }
}

#[cfg(not(windows))]
fn replace_file(tmp: &Path, target: &Path) -> std::io::Result<()> {
    fs::rename(tmp, target)
}

#[cfg(unix)]
struct DirLock(File);

#[cfg(unix)]
impl Drop for DirLock {
    fn drop(&mut self) {
        use std::os::fd::AsRawFd;
        // SAFETY: дескриптор принадлежит File и жив до конца drop.
        unsafe {
            libc::flock(self.0.as_raw_fd(), libc::LOCK_UN);
        }
    }
}

#[cfg(unix)]
fn lock_dir(dir: &Path) -> Result<Option<DirLock>> {
    use std::os::fd::AsRawFd;
    let file = File::open(dir)?;
    let fd = file.as_raw_fd();
    loop {
        // SAFETY: flock — блокирующий системный вызов над валидным дескриптором.
        let rc = unsafe { libc::flock(fd, libc::LOCK_EX) };
        if rc == 0 {
            return Ok(Some(DirLock(file)));
        }
        let err = std::io::Error::last_os_error();
        if err.kind() == std::io::ErrorKind::Interrupted {
            continue;
        }
        return Err(err.into());
    }
}

#[cfg(not(unix))]
fn lock_dir(_dir: &Path) -> Result<Option<()>> {
    Ok(None)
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

/// Оставить в каталоге не больше `keep` последних снимков «Нити»
/// (`nit-ГГГГ-ММ-ДД.db` и `nit-ГГГГ-ММ-ДДTHH-MM-SS[-N].db`).
/// Возвращает число удалённых файлов.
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
    // Сортируем по разобранному времени, а не по строке: суффикс `-2`
    // лексикографически меньше `.db`, но создан позже базового снимка.
    // Дневной снимок дня считается более ранним, чем страховочные в тот же день.
    names.sort_by_cached_key(|name| snapshot_sort_key(name));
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
    snapshot_sort_key(name).is_some()
}

/// Ключ хронологического порядка для имени снимка:
/// `(дата, время, суффикс)`; у дневного снимка время пустое, у базового
/// страховочного суффикс 0, у `-N` — N.
fn snapshot_sort_key(name: &str) -> Option<(String, String, u32)> {
    let stem = name.strip_prefix(PREFIX)?.strip_suffix(SUFFIX)?;
    if stem.len() == 10 {
        NaiveDate::parse_from_str(stem, "%Y-%m-%d").ok()?;
        return Some((stem.to_string(), String::new(), 0));
    }
    // nit-YYYY-MM-DDTHH-MM-SS или nit-YYYY-MM-DDTHH-MM-SS-N
    if stem.len() < 19 || stem.as_bytes().get(10) != Some(&b'T') {
        return None;
    }
    let (date, time) = stem.split_at(10);
    NaiveDate::parse_from_str(date, "%Y-%m-%d").ok()?;
    let time = &time[1..];
    let mut parts = time.split('-');
    let (Some(h), Some(m), Some(s)) = (parts.next(), parts.next(), parts.next()) else {
        return None;
    };
    let suffix = match parts.next() {
        Some(suffix) => {
            if suffix.is_empty() || !suffix.chars().all(|c| c.is_ascii_digit()) {
                return None;
            }
            suffix.parse::<u32>().ok()?
        }
        None => 0,
    };
    if parts.next().is_some() {
        return None;
    }
    let valid_two = |part: &str| part.len() == 2 && part.chars().all(|c| c.is_ascii_digit());
    if !valid_two(h) || !valid_two(m) || !valid_two(s) {
        return None;
    }
    let (Ok(h), Ok(m), Ok(s)) = (h.parse::<u32>(), m.parse::<u32>(), s.parse::<u32>()) else {
        return None;
    };
    if h >= 24 || m >= 60 || s >= 60 {
        return None;
    }
    Some((date.to_string(), format!("{h:02}-{m:02}-{s:02}"), suffix))
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn day(y: i32, m: u32, d: u32) -> DateTime<Local> {
        Local.with_ymd_and_hms(y, m, d, 12, 0, 0).single().unwrap()
    }

    fn moment(y: i32, m: u32, d: u32, h: u32, min: u32, s: u32) -> DateTime<Local> {
        Local.with_ymd_and_hms(y, m, d, h, min, s).single().unwrap()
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

    fn count_rows(path: &Path) -> i64 {
        Connection::open(path)
            .unwrap()
            .query_row("SELECT COUNT(*) FROM t", [], |row| row.get(0))
            .unwrap()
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
    fn safety_snapshots_keep_intermediate_and_deleted_state() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("backups");
        let conn = conn_with_value("первая");
        let now = moment(2026, 12, 27, 15, 30, 12);

        let first = safety_snapshot(&conn, &dir, now).unwrap().unwrap();
        assert_eq!(
            first.file_name().unwrap().to_string_lossy(),
            "nit-2026-12-27T15-30-12.db"
        );
        conn.execute("INSERT INTO t (v) VALUES ('вторая');", [])
            .unwrap();
        let second = safety_snapshot(&conn, &dir, now).unwrap().unwrap();
        assert_eq!(
            second.file_name().unwrap().to_string_lossy(),
            "nit-2026-12-27T15-30-12-2.db"
        );
        conn.execute("DELETE FROM t WHERE v = 'первая';", [])
            .unwrap();
        daily_snapshot(&conn, &dir, now).unwrap();

        // Страховочные снимки сохраняют обе версии до удаления, дневной — после.
        assert_eq!(count_rows(&first), 1);
        assert_eq!(count_rows(&second), 2);
        assert_eq!(count_rows(&dir.join("nit-2026-12-27.db")), 1);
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

    #[cfg(unix)]
    #[test]
    fn read_only_dir_fails_without_touching_existing_snapshots() {
        use std::os::unix::fs::PermissionsExt;
        // SAFETY: geteuid — простой системный вызов без указателей.
        if unsafe { libc::geteuid() } == 0 {
            return; // root игнорирует режим каталога
        }
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("backups");
        fs::create_dir(&dir).unwrap();
        let old = dir.join("nit-2026-12-26.db");
        fs::write(&old, "old").unwrap();
        let mut perms = fs::metadata(&dir).unwrap().permissions();
        perms.set_mode(0o555);
        fs::set_permissions(&dir, perms).unwrap();
        let conn = conn_with_value("x");

        let result = daily_snapshot(&conn, &dir, day(2026, 12, 27));

        let mut perms = fs::metadata(&dir).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&dir, perms).unwrap();
        assert!(result.is_err(), "в каталог без записи снимок не пишется");
        assert_eq!(fs::read_to_string(&old).unwrap(), "old");
        assert_eq!(snapshot_files(&dir), vec!["nit-2026-12-26.db"]);
    }

    #[test]
    fn snapshot_name_matches_only_valid_dates_and_times() {
        assert!(is_snapshot_name("nit-2026-12-27.db"));
        assert!(is_snapshot_name("nit-2026-12-27T15-30-12.db"));
        assert!(is_snapshot_name("nit-2026-12-27T15-30-12-2.db"));
        assert!(!is_snapshot_name("nit-2026-13-40.db"));
        assert!(!is_snapshot_name("nit-2026-12-27T25-00-00.db"));
        assert!(!is_snapshot_name("nit-2026-12-27.db.tmp"));
        assert!(!is_snapshot_name(".nit-2026-12-27.db.123.tmp"));
        assert!(!is_snapshot_name("other.db"));
        assert!(!is_snapshot_name("nit-2026-12-27.sqlite"));
    }

    #[test]
    fn prunes_safety_snapshots_in_chronological_order_with_suffixes() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        for (name, value) in [
            ("nit-2026-12-27.db", "daily"),
            ("nit-2026-12-27T15-30-12.db", "base"),
            ("nit-2026-12-27T15-30-12-2.db", "second"),
            ("nit-2026-12-27T15-30-12-3.db", "third"),
            ("nit-2026-12-27T15-30-12-10.db", "tenth"),
        ] {
            fs::write(dir.join(name), value).unwrap();
        }
        let removed = prune_snapshots(dir, 2).unwrap();
        assert_eq!(removed, 3);
        let remaining = snapshot_files(dir);
        assert_eq!(
            remaining,
            vec![
                "nit-2026-12-27T15-30-12-10.db",
                "nit-2026-12-27T15-30-12-3.db"
            ]
        );
        // Суффикс -10 новее -3, хотя лексикографически меньше.
        assert_eq!(
            fs::read_to_string(dir.join("nit-2026-12-27T15-30-12-10.db")).unwrap(),
            "tenth"
        );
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

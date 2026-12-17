//! The store is encrypted at rest: every page of the database file, the search
//! index and the vectors included, so a copy of the data directory (a backup,
//! a synced folder, a disk image) does not reveal memory.
//!
//! Each store has its own random 256-bit key, kept apart from the data
//! directory: in the login Keychain on macOS, in a file under
//! `$XDG_CONFIG_HOME/delias/keys` elsewhere, or wherever `DELIAS_KEY_FILE`
//! says. `connect` is the one way any process opens a store; it fetches the
//! key, makes one for a new store, and encrypts a store left from a version
//! that did not.

use anyhow::{Context, Result, bail};
use rusqlite::{Connection, ErrorCode};
use std::path::{Path, PathBuf};

/// What `Key::shown` puts in front of the hex.
pub const SHOWN_PREFIX: &str = "delias-key-";

/// A store's key. Deliberately without `Debug`, so it cannot end up in a log.
pub struct Key([u8; 32]);

impl Key {
    pub fn random() -> Result<Self> {
        let mut bytes = [0u8; 32];
        std::io::Read::read_exact(&mut std::fs::File::open("/dev/urandom")?, &mut bytes)
            .context("reading random bytes for the store's key")?;
        Ok(Self(bytes))
    }

    /// 64 hex characters, as `hex` writes them, with or without the prefix
    /// `shown` puts in front; surrounding space is ignored.
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        let text = text.strip_prefix(SHOWN_PREFIX).unwrap_or(text);
        if text.len() != 64 || !text.is_ascii() {
            return None;
        }
        let mut bytes = [0u8; 32];
        for (i, b) in bytes.iter_mut().enumerate() {
            *b = u8::from_str_radix(&text[2 * i..2 * i + 2], 16).ok()?;
        }
        Some(Self(bytes))
    }

    pub fn hex(&self) -> String {
        self.0.iter().map(|b| format!("{b:02x}")).collect()
    }

    /// The form `delias key show` prints: a prefix of its own, so the key is
    /// recognised and redacted wherever the printout lands, in any order.
    pub fn shown(&self) -> String {
        format!("{SHOWN_PREFIX}{}", self.hex())
    }

    /// The form the cipher takes a raw key in. A raw key skips the password
    /// derivation, which would add a tenth of a second to every open and buys
    /// nothing for a key that is already 256 random bits.
    fn sql(&self) -> String {
        format!("x'{}'", self.hex())
    }
}

/// Where a store's key is kept.
pub enum Place {
    File(PathBuf),
    /// A generic password in the login Keychain: service `delias`, account
    /// the store's directory, so each store has its own.
    Keychain(String),
}

impl Place {
    /// Where the key of the store at `db` lives.
    pub fn for_store(db: &Path) -> Result<Self> {
        let dir = store_dir(db);
        // Unit tests never reach the Keychain or the user's config directory:
        // the key sits beside the store's directory, and `store::scratch`
        // removes it with that directory. First, because they replace and
        // delete keys, and a key file the shell names is the developer's own.
        if cfg!(test) {
            return Ok(Self::File(with_suffix(&dir, ".key")));
        }
        if let Some(file) = crate::config::var_os("DELIAS_KEY_FILE").map(PathBuf::from) {
            if !file.is_absolute() {
                bail!(
                    "DELIAS_KEY_FILE is {file:?}, which is not a full path: it would name \
                     another file in every directory Delias starts in, and the store's key \
                     would be lost from the next one. Give the full path of the key file"
                );
            }
            return Ok(Self::File(file));
        }
        if cfg!(target_os = "macos") {
            return Ok(Self::Keychain(dir.to_string_lossy().into_owned()));
        }
        // Never a relative path: the key would land in whatever directory
        // the process happened to start in, and be lost from the next one.
        let base = dirs::config_dir().context(
            "there is no home or config directory to keep the store's key in: \
             set HOME, XDG_CONFIG_HOME or DELIAS_KEY_FILE",
        )?;
        Ok(Self::File(keys_in(&base.join("delias"), &dir)))
    }

    pub fn load(&self) -> Result<Option<Key>> {
        let text = match self {
            Self::File(path) => match std::fs::read_to_string(path) {
                Ok(text) => text,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
                Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
            },
            Self::Keychain(account) => match keychain::get(account)? {
                Some(text) => text,
                None => return Ok(None),
            },
        };
        Key::parse(&text)
            .map(Some)
            .with_context(|| format!("{self} does not hold a Delias key"))
    }

    /// Keep `key` unless a key is there already, and return whichever is
    /// kept. A file is linked into place whole, so two stores sharing one
    /// `DELIAS_KEY_FILE` never read a key half written or take different ones.
    fn create(&self, key: Key) -> Result<Key> {
        match self {
            Self::File(path) => {
                let tmp = write_private(path, &key)?;
                let linked = std::fs::hard_link(&tmp, path);
                std::fs::remove_file(&tmp).ok();
                match linked {
                    Ok(()) => {
                        flush_dir(dir_of(path));
                        Ok(key)
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => self
                        .load()?
                        .with_context(|| format!("{} vanished", path.display())),
                    Err(e) => Err(e).with_context(|| format!("writing {}", path.display())),
                }
            }
            // Only ever called under the lock `locked_key` takes, so nothing
            // else of ours writes this item meanwhile.
            Self::Keychain(_) => {
                self.replace(&key)?;
                Ok(key)
            }
        }
    }

    /// Keep `key`, whatever was there.
    pub fn replace(&self, key: &Key) -> Result<()> {
        match self {
            Self::File(path) => {
                let tmp = write_private(path, key)?;
                std::fs::rename(&tmp, path)
                    .with_context(|| format!("writing {}", path.display()))?;
                flush_dir(dir_of(path));
            }
            Self::Keychain(account) => keychain::set(account, &key.hex())?,
        }
        // Read back: a key that did not stick is found out now, while the
        // person who has it is here, and not at the next start.
        match self.load()? {
            Some(kept) if kept.0 == key.0 => Ok(()),
            _ => bail!("{self} did not keep the key"),
        }
    }
}

impl std::fmt::Display for Place {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::File(path) => write!(f, "{}", path.display()),
            Self::Keychain(account) => write!(
                f,
                "the login Keychain (service {}, account {account})",
                keychain::SERVICE
            ),
        }
    }
}

/// The store's directory as the system names it, so a link to it or a
/// relative path finds the same key.
///
/// Known limit: a data directory moved or restored to another path finds no
/// key there until `delias key restore` puts it back.
fn store_dir(db: &Path) -> PathBuf {
    let dir = dir_of(db);
    dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf())
}

/// The directory `path` is in, `.` for a bare name.
fn dir_of(path: &Path) -> &Path {
    match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    }
}

/// Make a name just put into `dir` survive a power cut. Some file systems
/// refuse this for a directory; what was written is there all the same.
fn flush_dir(dir: &Path) {
    if let Err(e) = std::fs::File::open(dir).and_then(|d| d.sync_all()) {
        tracing::warn!("could not flush {}: {e}", dir.display());
    }
}

/// `<base>/keys/<hash of dir>`: one file per store.
fn keys_in(base: &Path, dir: &Path) -> PathBuf {
    // FNV-1a: stable across builds, which the standard library's hasher is not.
    let hash = dir
        .as_os_str()
        .as_encoded_bytes()
        .iter()
        .fold(0xcbf2_9ce4_8422_2325u64, |h, b| {
            (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3)
        });
    base.join("keys").join(format!("{hash:016x}"))
}

/// The key in a new owner-only file beside `path`, in owner-only directories.
fn write_private(path: &Path, key: &Key) -> Result<PathBuf> {
    let dir = dir_of(path);
    let made: Vec<&Path> = dir.ancestors().take_while(|d| !d.exists()).collect();
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder
        .create(dir)
        .with_context(|| format!("creating {}", dir.display()))?;
    for d in made {
        flush_dir(dir_of(d));
    }
    let tmp = with_suffix(path, &format!(".tmp-{}", std::process::id()));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options
        .open(&tmp)
        .with_context(|| format!("writing {}", tmp.display()))?;
    std::io::Write::write_all(&mut file, format!("{}\n", key.hex()).as_bytes())?;
    file.sync_all()?;
    Ok(tmp)
}

pub(crate) fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut s = path.as_os_str().to_owned();
    s.push(suffix);
    PathBuf::from(s)
}

/// Whether `path` is a SQLite database that is not encrypted.
pub fn is_plaintext(path: &Path) -> bool {
    let mut head = [0u8; 16];
    std::fs::File::open(path)
        .and_then(|mut f| std::io::Read::read_exact(&mut f, &mut head))
        .is_ok_and(|()| &head == b"SQLite format 3\0")
}

/// Whether the store at `db`, links followed, is the file `path` or in the
/// directory `path`: what advice to delete something must ask of it first.
pub fn holds_store(path: &Path, db: &Path) -> bool {
    path.canonicalize()
        .is_ok_and(|p| db.canonicalize().is_ok_and(|db| db.starts_with(p)))
}

/// Open the store at `path`, its key from `place`.
///
/// A new store gets a new key. A store still in plaintext is encrypted first
/// (`encrypt_in_place`); when that cannot happen now, because another process
/// has the file open or the copy did not check out, it is opened as it is and
/// encryption is tried again at the next open.
pub fn connect(path: &Path, place: &Place) -> Result<Connection> {
    cipher_ready();
    if path == Path::new(":memory:") || under_old_name(path) {
        return Ok(Connection::open(path)?);
    }
    let fresh = std::fs::metadata(path).map_or(true, |m| m.len() == 0);
    if !fresh && !is_plaintext(path) {
        let key = place.load()?.with_context(|| {
            format!(
                "{} is encrypted, and its key is not in {place}. {RESTORE}",
                path.display()
            )
        })?;
        return open_with(path, &key, place);
    }
    let (_lock, key) = locked_key(path, place)?;
    if is_plaintext(path) {
        match encrypt_in_place(path, &key) {
            Ok(true) => tracing::info!("{} is now encrypted", path.display()),
            Ok(false) => {
                tracing::warn!(
                    "{} is open in another process; it stays unencrypted until the next start",
                    path.display()
                );
                return held_open(path);
            }
            Err(e) => {
                tracing::warn!(
                    "could not encrypt {}, which stays as it was for now: {e:#}",
                    path.display()
                );
                return held_open(path);
            }
        }
    }
    open_with(path, &key, place)
}

/// The plaintext store at `path`, held open as far as `encrypt_in_place` can
/// tell. A connection that has read nothing yet holds no lock, so another
/// process could encrypt the store and replace the file under it, and none of
/// its writes would reach the store. One that has read through the
/// write-ahead log keeps its lock for as long as it is open.
fn held_open(path: &Path) -> Result<Connection> {
    let conn = Connection::open(path)?;
    conn.pragma_update(None, "journal_mode", "WAL")?;
    Ok(conn)
}

/// A store still under the old name is moved by the daemon first
/// (`rename::migrate`), which reads it as it is; it is encrypted after.
fn under_old_name(path: &Path) -> bool {
    path.file_name()
        .is_some_and(|n| n == format!("{}.db", crate::rename::OLD).as_str())
}

/// The store directory's lock, held while it lives, and the store's key,
/// made now if there is none. Making a key and encrypting a store happen
/// once, by one process: a daemon and a command started together would
/// otherwise each make their own key, and only one of them can be kept.
/// The directory is the real file's, so every link to a store takes one lock.
fn locked_key(path: &Path, place: &Place) -> Result<(std::fs::File, Key)> {
    let real = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    let dir = std::fs::File::open(store_dir(&real))?;
    dir.lock()?;
    let key = match place.load()? {
        Some(key) => key,
        None => place.create(Key::random()?)?,
    };
    Ok((dir, key))
}

/// Encrypt the plaintext store at `path` now, saying why not when it cannot
/// be: `Ok(false)` when another process has it open, an error when the copy
/// could not be made or did not check out, or the store is still under the
/// old name, where everything reads it as plaintext.
pub fn encrypt_now(path: &Path, place: &Place) -> Result<bool> {
    if under_old_name(path) {
        bail!("it is from before the rename to Delias; run `delias daemon start`, which moves it");
    }
    let (_lock, key) = locked_key(path, place)?;
    if !is_plaintext(path) {
        return Ok(true);
    }
    encrypt_in_place(path, &key)
}

/// What every message about a key that does not open the store ends with.
const RESTORE: &str = "If you have the key (`delias key show` prints it where the store opens), \
                       run `delias key restore` and paste it.";

fn open_with(path: &Path, key: &Key, place: &Place) -> Result<Connection> {
    let conn = keyed(path, key)?;
    match conn.query_row("SELECT count(*) FROM sqlite_master", [], |_| Ok(())) {
        Ok(()) => Ok(conn),
        Err(rusqlite::Error::SqliteFailure(e, _)) if e.code == ErrorCode::NotADatabase => bail!(
            "{} is encrypted, and the key in {place} does not open it. {RESTORE}",
            path.display()
        ),
        Err(e) => Err(e.into()),
    }
}

/// The first use of SQLite in a process, made once and finished before any
/// store is opened. SQLite reports itself ready before the cipher has set
/// itself up, so a thread that opened a store while another was the first to
/// use SQLite could have its key refused: on a loaded Linux machine in 35 of
/// 24,000 processes of three threads, and with this in none of as many.
fn cipher_ready() {
    static READY: std::sync::Once = std::sync::Once::new();
    READY.call_once(|| drop(Connection::open_in_memory()));
}

fn keyed(path: &Path, key: &Key) -> Result<Connection> {
    cipher_ready();
    let conn = Connection::open(path)?;
    conn.execute_batch(&format!("PRAGMA key = \"{}\"; {}", key.sql(), cipher("")))?;
    Ok(conn)
}

/// How every page is sealed, for the database `schema` names (`""` for the
/// main one): AES-256-CBC with a fresh IV per page, and no per-page HMAC.
/// A recall reads every vector in view, one page per row, and the HMAC was
/// most of what that cost: with it (SHA-512 or SHA-256) recall p95 on 50,000
/// memories was 57 or 48 ms against a 50 ms budget, without it 36, against
/// 31 unencrypted (bench/README.md, "The store encrypted"). Larger pages are
/// worse, not better: each row read decrypts a whole page.
///
/// The version is named because the file does not say which one sealed it: a
/// build with a later cipher library would try its own defaults and find no
/// store readable. `tests/fixtures/encrypted.db` holds later builds to it.
///
/// Known limit: someone who can write the file can alter pages or put back
/// older copies of them, page by page, undetected. What this is for is that
/// a copy cannot be read.
fn cipher(schema: &str) -> String {
    format!(
        "PRAGMA {schema}cipher_compatibility = 4; \
         PRAGMA {schema}cipher_use_hmac = OFF;"
    )
}

/// Whether `key` opens the encrypted store at `path`.
pub fn opens(path: &Path, key: &Key) -> bool {
    keyed(path, key).is_ok_and(|c| {
        c.query_row("SELECT count(*) FROM sqlite_master", [], |_| Ok(()))
            .is_ok()
    })
}

/// Replace the plaintext store at `path` with an encrypted copy, under `key`.
/// `Ok(false)` when another process has it open, so the copy could miss
/// what that process writes next.
///
/// Safe to stop at any point: until the rename the plaintext store is whole
/// and the next open starts over; after it, the encrypted one is whole and the
/// plaintext file is gone. The key is kept before any of this begins, so
/// there is never an encrypted file without its key.
///
/// Known limit: a process of an older version, which takes no lock, could
/// open the file after the check that nothing has it open and write to the
/// plaintext file that is then replaced. `install` and `update` stop the old
/// daemon before anything of the new version opens the store.
fn encrypt_in_place(path: &Path, key: &Key) -> Result<bool> {
    // Renamed over a link, the copy would replace the link and leave the
    // plaintext file it names.
    let path = &path.canonicalize()?;
    let tmp = with_suffix(path, ".encrypting");
    // Cleared before, because a run that was killed leaves its copy, which is
    // never resumed; and after a failure, because on a full disk what is left
    // of the copy would keep it full.
    let clear = || {
        for suffix in ["", "-journal", "-wal", "-shm"] {
            std::fs::remove_file(with_suffix(&tmp, suffix)).ok();
        }
    };
    clear();
    let done = replace_with_copy(path, &tmp, key);
    if done.is_err() {
        clear();
    }
    done
}

/// `encrypt_in_place`, the copy made at `tmp`.
fn replace_with_copy(path: &Path, tmp: &Path, key: &Key) -> Result<bool> {
    // ATTACH takes a path as text. A name that is not UTF-8 would reach it
    // altered, naming another, empty database, and the copy of nothing
    // would then replace the store.
    let Some(tmp_name) = tmp.to_str() else {
        bail!("{} is not a UTF-8 path", path.display());
    };
    let plain = Connection::open(path)?;
    // Leaving the write-ahead log is allowed only to the one connection that
    // has the file open, and folds the log into the file: both are wanted.
    match plain.query_row("PRAGMA journal_mode = DELETE", [], |r| {
        r.get::<_, String>(0)
    }) {
        Ok(mode) if mode.eq_ignore_ascii_case("delete") => {}
        Ok(_) => return Ok(false),
        Err(rusqlite::Error::SqliteFailure(e, _)) if e.code == ErrorCode::DatabaseBusy => {
            return Ok(false);
        }
        Err(e) => return Err(e.into()),
    }
    plain.execute(
        "ATTACH DATABASE ?1 AS enc KEY ?2",
        [tmp_name, key.sql().as_str()],
    )?;
    plain.execute_batch(&cipher("enc."))?;
    plain.query_row("SELECT sqlcipher_export('enc')", [], |_| Ok(()))?;
    let version: i64 = plain.query_row("PRAGMA main.user_version", [], |r| r.get(0))?;
    plain.pragma_update(Some("enc"), "user_version", version)?;
    plain.execute("DETACH DATABASE enc", [])?;
    drop(plain);
    check_copy(path, tmp, key).context("the encrypted copy does not match")?;
    std::fs::File::open(tmp)?.sync_all()?;
    // Emptied when the log was left; a stale one would be replayed onto the
    // encrypted file.
    for suffix in ["-wal", "-shm"] {
        std::fs::remove_file(with_suffix(path, suffix)).ok();
    }
    std::fs::rename(tmp, path)?;
    flush_dir(dir_of(path));
    Ok(true)
}

/// The encrypted copy at `tmp` holds what the plaintext store holds: it is
/// sound, every table has as many rows, each memory kept its row number
/// (which the search index points by), and a search finds the same rows.
fn check_copy(plain: &Path, tmp: &Path, key: &Key) -> Result<()> {
    let enc = keyed(tmp, key)?;
    let sound: String = enc.query_row("PRAGMA integrity_check", [], |r| r.get(0))?;
    if sound != "ok" {
        bail!("integrity check: {sound}");
    }
    let Some(plain_name) = plain.to_str() else {
        bail!("{} is not a UTF-8 path", plain.display());
    };
    enc.execute("ATTACH DATABASE ?1 AS plain KEY ''", [plain_name])?;
    let tables: Vec<String> = enc
        .prepare("SELECT name FROM plain.sqlite_master WHERE type = 'table' AND rootpage > 0")?
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    // A store always has its memories table: without one, what was compared
    // is not the store, and every check below would pass on nothing.
    if !tables.iter().any(|t| t == "memories") {
        bail!("{} as read holds no memories table", plain.display());
    }
    for t in &tables {
        let count = |schema: &str| -> rusqlite::Result<i64> {
            enc.query_row(
                &format!(
                    "SELECT count(*) FROM {schema}.\"{}\"",
                    t.replace('"', "\"\"")
                ),
                [],
                |r| r.get(0),
            )
        };
        let (a, b) = (count("plain")?, count("main")?);
        if a != b {
            bail!("{t}: {a} rows, {b} in the copy");
        }
    }
    let moved: i64 = enc.query_row(
        "SELECT count(*) FROM (SELECT rowid, id FROM plain.memories \
         EXCEPT SELECT rowid, id FROM main.memories)",
        [],
        |r| r.get(0),
    )?;
    if moved != 0 {
        bail!("{moved} memories changed row number");
    }
    let probe: Option<String> = enc
        .query_row(
            "SELECT content FROM plain.memories WHERE status = 'active' \
             ORDER BY rowid DESC LIMIT 1",
            [],
            |r| r.get(0),
        )
        .ok();
    let word = probe.as_deref().and_then(|c| {
        c.split(|ch: char| !ch.is_alphanumeric())
            .find(|w| w.chars().count() >= 3)
            .map(|w| format!("\"{w}\""))
    });
    if let Some(word) = word {
        let found = |schema: &str| -> rusqlite::Result<Vec<i64>> {
            enc.prepare(&format!(
                "SELECT rowid FROM {schema}.memories_fts(?1) ORDER BY rowid"
            ))?
            .query_map([&word], |r| r.get(0))?
            .collect()
        };
        if found("plain")? != found("main")? {
            bail!("a search for {word} finds different memories");
        }
    }
    Ok(())
}

#[cfg(target_os = "macos")]
mod keychain {
    use anyhow::{Context, Result, bail};
    use std::io::Write;
    use std::os::unix::ffi::OsStrExt;
    use std::path::PathBuf;
    use std::process::{Command, Output, Stdio};
    use std::time::{Duration, Instant};

    pub const SERVICE: &str = "delias";
    /// Through the system's own tool rather than the Security framework: an
    /// item's access list trusts the program that made it, and Delias is
    /// unsigned and replaced at every update, so a new build reading an item
    /// an old build made would stop for a dialog no one sees. The tool makes
    /// and reads every item, so the reader is always the program trusted.
    #[cfg(not(test))]
    fn security() -> Result<PathBuf> {
        Ok(PathBuf::from("/usr/bin/security"))
    }

    // Tests name a stand-in per thread, and without one get none: the real
    // tool is never run from a test.
    #[cfg(test)]
    thread_local! {
        pub static STAND_IN: std::cell::RefCell<Option<PathBuf>> =
            const { std::cell::RefCell::new(None) };
    }

    #[cfg(test)]
    fn security() -> Result<PathBuf> {
        STAND_IN
            .with(|s| s.borrow().clone())
            .context("no Keychain in tests")
    }

    /// How long the tool may take. A locked login Keychain makes it wait on
    /// an unlock dialog, for minutes or for ever when no one is at the
    /// screen, and every hook would wait behind it.
    const DEADLINE: Duration = if cfg!(test) {
        // Room for a script to start on a busy machine.
        Duration::from_secs(2)
    } else {
        Duration::from_secs(5)
    };

    /// What to do about a Keychain that stays locked.
    const UNLOCK: &str = "Unlock it (log in at the Mac, or run `security unlock-keychain` \
                          in a terminal) and try again";

    /// Run the tool with `args`, `input` on its standard input, and give up
    /// at the deadline: the tool is killed and reaped, and the error says the
    /// Keychain is probably locked.
    fn run(args: &[&std::ffi::OsStr], input: Option<&str>) -> Result<Output> {
        let mut child = Command::new(security()?)
            .args(args)
            .stdin(if input.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .context("starting the Keychain tool")?;
        if let Some(input) = input {
            // A line far smaller than a pipe holds: written whether or not
            // the tool is reading yet. A tool that has already gone says why
            // in its exit status, and a key it never got fails the read-back.
            let mut stdin = child.stdin.take().expect("piped");
            stdin.write_all(input.as_bytes()).ok();
        }
        let start = Instant::now();
        while child.try_wait()?.is_none() {
            if start.elapsed() >= DEADLINE {
                child.kill().ok();
                child.wait().ok();
                bail!(
                    "the login Keychain did not answer within {} s; it is probably locked \
                     and waiting for its password. {UNLOCK}",
                    DEADLINE.as_secs_f32()
                );
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        Ok(child.wait_with_output()?)
    }

    /// The error for a reply that is neither the key nor "not found".
    fn refused(what: &str, out: &Output) -> anyhow::Error {
        let said = String::from_utf8_lossy(&out.stderr);
        // errSecInteractionNotAllowed, which the tool exits with as 36: the
        // Keychain is locked and there is no screen to ask on, as over SSH.
        if out.status.code() == Some(36) || said.contains("User interaction is not allowed") {
            return anyhow::anyhow!(
                "the login Keychain is locked, and this session cannot show the dialog that \
                 unlocks it (as over SSH). Run `security unlock-keychain` in this session and \
                 try again"
            );
        }
        anyhow::anyhow!("the login Keychain did not {what}: {}", said.trim())
    }

    /// The login Keychain, named outright. The tool finds the default one
    /// through HOME, and a second profile runs with HOME set elsewhere, where
    /// it finds none: a read then says "not found" and a write is refused.
    fn login_keychain() -> Result<PathBuf> {
        let dir = account_home()?.join("Library/Keychains");
        let db = dir.join("login.keychain-db");
        Ok(if db.exists() {
            db
        } else {
            dir.join("login.keychain")
        })
    }

    /// This account's home directory from the system's account records,
    /// whatever HOME says.
    fn account_home() -> Result<PathBuf> {
        let mut pwd: libc::passwd = unsafe { std::mem::zeroed() };
        let mut buf = vec![0 as libc::c_char; 16 * 1024];
        let mut found: *mut libc::passwd = std::ptr::null_mut();
        // SAFETY: every pointer is to memory owned here and outlives the call;
        // `pw_dir` points into `buf`, read before `buf` is dropped.
        let status = unsafe {
            libc::getpwuid_r(
                libc::getuid(),
                &mut pwd,
                buf.as_mut_ptr(),
                buf.len(),
                &mut found,
            )
        };
        if status != 0 || found.is_null() || pwd.pw_dir.is_null() {
            bail!("this account has no home directory in the system's records");
        }
        let dir = unsafe { std::ffi::CStr::from_ptr(pwd.pw_dir) };
        Ok(PathBuf::from(std::ffi::OsStr::from_bytes(dir.to_bytes())))
    }

    pub fn get(account: &str) -> Result<Option<String>> {
        let keychain = login_keychain()?;
        let words = ["find-generic-password", "-s", SERVICE, "-a", account, "-w"];
        let mut args: Vec<&std::ffi::OsStr> = words.iter().map(std::ffi::OsStr::new).collect();
        args.push(keychain.as_os_str());
        let out = run(&args, None)?;
        match out.status.code() {
            Some(0) => Ok(Some(
                String::from_utf8_lossy(&out.stdout).trim().to_string(),
            )),
            // errSecItemNotFound
            Some(44) => Ok(None),
            _ => Err(refused("give the store's key", &out)),
        }
    }

    /// The key goes to the tool on its standard input, never as an argument,
    /// where any process could read it from the process list.
    pub fn set(account: &str, hex: &str) -> Result<()> {
        let keychain = login_keychain()?;
        let keychain = keychain.to_string_lossy();
        for path in [account, keychain.as_ref()] {
            if path.contains(['"', '\\', '\n']) {
                bail!("{path} cannot be named to the Keychain tool");
            }
        }
        let line = format!(
            "add-generic-password -U -s {SERVICE} -a \"{account}\" -w {hex} \"{keychain}\"\n"
        );
        let out = run(&["-i".as_ref()], Some(&line))?;
        if !out.status.success() {
            return Err(refused("take the store's key", &out));
        }
        Ok(())
    }
}

/// Never reached: `Place::for_store` names the Keychain only on macOS.
#[cfg(not(target_os = "macos"))]
mod keychain {
    use anyhow::{Result, bail};

    pub const SERVICE: &str = "delias";

    pub fn get(_account: &str) -> Result<Option<String>> {
        bail!("there is no Keychain on this system")
    }

    pub fn set(_account: &str, _hex: &str) -> Result<()> {
        bail!("there is no Keychain on this system")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(name: &str) -> PathBuf {
        let d = crate::store::scratch(&format!("delias-encrypt-{name}"));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn a_key_round_trips_through_its_hex_and_rejects_anything_else() {
        let key = Key::random().unwrap();
        assert_eq!(Key::parse(&format!("  {}\n", key.hex())).unwrap().0, key.0);
        assert!(Key::parse(&key.hex()[..63]).is_none());
        assert!(Key::parse(&"g".repeat(64)).is_none());
        assert_eq!(Key::parse(&key.shown()).unwrap().0, key.0);
    }

    #[test]
    fn two_stores_get_two_keys() {
        let (a, b) = (dir("two-a").join("t.db"), dir("two-b").join("t.db"));
        let (pa, pb) = (Place::for_store(&a).unwrap(), Place::for_store(&b).unwrap());
        crate::store::Store::open(&a).unwrap();
        crate::store::Store::open(&b).unwrap();
        let (ka, kb) = (pa.load().unwrap().unwrap(), pb.load().unwrap().unwrap());
        assert_ne!(ka.0, kb.0);
        // Each opens its own store and not the other.
        assert!(opens(&a, &ka) && opens(&b, &kb));
        assert!(!opens(&a, &kb));
        // A path through a link to the directory finds the same key.
        let link = dir("two-link").join("to-a");
        std::os::unix::fs::symlink(a.parent().unwrap(), &link).unwrap();
        let through = Place::for_store(&link.join("t.db"))
            .unwrap()
            .load()
            .unwrap()
            .unwrap();
        assert_eq!(through.0, ka.0);
    }

    #[test]
    fn a_new_store_is_encrypted_and_its_key_kept_outside_it() {
        let db = dir("new").join("t.db");
        crate::store::Store::open(&db).unwrap();
        let mut head = [0u8; 16];
        std::io::Read::read_exact(&mut std::fs::File::open(&db).unwrap(), &mut head).unwrap();
        assert_ne!(&head, b"SQLite format 3\0");
        let Place::File(file) = Place::for_store(&db).unwrap() else {
            panic!("tests keep keys in files")
        };
        assert!(!file.starts_with(db.parent().unwrap()));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&file).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }

    /// A store made by a version without encryption, with something in it
    /// to search for, and rows deleted so the row numbers have gaps.
    fn plaintext_store(db: &Path) -> Vec<String> {
        // Built by the real schema, then taken back to plaintext by hand: the
        // only way to have a store as an older version left it.
        let enc = with_suffix(db, ".enc");
        let mut store = crate::store::Store::open(&enc).unwrap();
        let mut ids = Vec::new();
        for i in 0..40 {
            let m = crate::store::NewMemory::new(format!("postgres replica note {i}"));
            ids.push(store.insert(m).unwrap().id);
        }
        for id in ids.iter().step_by(3) {
            store.forget(id, true).unwrap();
        }
        store
            .conn
            .execute(
                "ATTACH DATABASE ?1 AS plain KEY ''",
                [db.to_string_lossy().as_ref()],
            )
            .unwrap();
        store
            .conn
            .query_row("SELECT sqlcipher_export('plain')", [], |_| Ok(()))
            .unwrap();
        let v: i64 = store
            .conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        store
            .conn
            .pragma_update(Some("plain"), "user_version", v)
            .unwrap();
        drop(store);
        assert!(is_plaintext(db));
        let plain = Connection::open(db).unwrap();
        plain
            .query_row("PRAGMA journal_mode = WAL", [], |_| Ok(()))
            .unwrap();
        plain
            .prepare("SELECT id FROM memories WHERE status = 'active' ORDER BY rowid")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    }

    fn found(store: &crate::store::Store, query: &str) -> Vec<String> {
        let mut ids: Vec<String> = store
            .search(query, &Default::default())
            .unwrap()
            .into_iter()
            .map(|h| h.memory.id)
            .collect();
        ids.sort();
        ids
    }

    #[test]
    fn a_plaintext_store_is_encrypted_on_first_open_with_nothing_lost() {
        let home = dir("migrate");
        let db = home.join("delias.db");
        let active = plaintext_store(&db);
        let before = {
            let plain = crate::store::Store {
                conn: Connection::open(&db).unwrap(),
            };
            found(&plain, "replica")
        };
        assert_eq!(before.len(), active.len());

        let store = crate::store::Store::open(&db).unwrap();
        assert!(!is_plaintext(&db), "still plaintext after the first open");
        assert_eq!(found(&store, "replica"), before);
        let all: i64 = store
            .conn
            .query_row("SELECT count(*) FROM memories", [], |r| r.get(0))
            .unwrap();
        assert_eq!(all as usize, active.len());
        drop(store);
        // Nothing is left beside it: no copy, and no log of the plaintext
        // file (the encrypted one's own log goes when its last user closes).
        for suffix in ["-wal", "-shm", "-journal", ".encrypting"] {
            assert!(!with_suffix(&db, suffix).exists(), "{suffix} left behind");
        }
        // And without its key it is unreadable.
        let bare = Connection::open(&db).unwrap();
        assert!(
            bare.query_row("SELECT count(*) FROM memories", [], |_| Ok(()))
                .is_err()
        );
    }

    /// The plaintext to get rid of is in the file a link names, not in the link.
    #[test]
    fn a_plaintext_store_behind_a_link_is_encrypted_where_it_is() {
        let (home, elsewhere) = (dir("link"), dir("link-target"));
        let (link, real) = (home.join("delias.db"), elsewhere.join("real.db"));
        let active = plaintext_store(&real);
        std::os::unix::fs::symlink(&real, &link).unwrap();
        for _ in 0..2 {
            let store = crate::store::Store::open(&link).unwrap();
            assert!(!is_plaintext(&real), "the file it names is still plaintext");
            assert_eq!(std::fs::read_link(&link).unwrap(), real);
            assert_eq!(found(&store, "replica").len(), active.len());
        }
        for suffix in ["-wal", "-shm", "-journal", ".encrypting"] {
            for db in [&link, &real] {
                let left = with_suffix(db, suffix);
                assert!(!left.exists(), "{} left behind", left.display());
            }
        }
    }

    /// Two copies made at once would each replace the file the other process
    /// goes on writing to, and what it saves there is lost.
    #[test]
    fn a_plaintext_store_behind_two_links_is_encrypted_by_one_of_them_at_a_time() {
        let shared = dir("two-links-target");
        let real = shared.join("real.db");
        let active = plaintext_store(&real);
        let place = Place::File(shared.join("key"));
        let [a, b] = ["two-links-a", "two-links-b"].map(|name| {
            let link = dir(name).join("delias.db");
            std::os::unix::fs::symlink(&real, &link).unwrap();
            link
        });
        let open = |link: &Path| crate::store::Store::open_keyed(link, &place).unwrap();
        let before = std::fs::read(&real).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let mut through_b = std::thread::scope(|s| {
            let (lock, _) = locked_key(&a, &place).unwrap();
            let opening = s.spawn(|| {
                let store = open(&b);
                tx.send(()).unwrap();
                store
            });
            let early = rx.recv_timeout(std::time::Duration::from_millis(500));
            assert!(early.is_err(), "opened while the other link held the lock");
            assert!(std::fs::read(&real).unwrap() == before, "file was touched");
            drop(lock);
            opening.join().unwrap()
        });
        assert!(!is_plaintext(&real));
        let mut through_a = open(&a);
        let note = |n: &str| crate::store::NewMemory::new(format!("postgres replica {n}"));
        through_a.insert(note("seen from a")).unwrap();
        through_b.insert(note("seen from b")).unwrap();
        for store in [&through_a, &through_b] {
            assert_eq!(found(store, "replica").len(), active.len() + 2);
        }
    }

    /// A store from before keys were redacted, still in plaintext, is
    /// redacted on its first open whether it is encrypted then or later.
    #[test]
    fn an_old_plaintext_store_is_redacted_whether_or_not_it_is_encrypted_now() {
        let key = format!("sk-ant-api03-{}", "Zq9xL2mK7vB4".repeat(5));
        for busy in [false, true] {
            let db = dir(&format!("redact-{busy}")).join("delias.db");
            let id = plaintext_store(&db).remove(0);
            let plain = Connection::open(&db).unwrap();
            plain
                .execute(
                    "UPDATE memories SET content = ?1 WHERE id = ?2",
                    [format!("ci reads {key}"), id.clone()],
                )
                .unwrap();
            plain.execute("DROP INDEX idx_mem_pins", []).unwrap();
            plain.execute("DROP TABLE memory_audience", []).unwrap();
            plain
                .execute_batch("DROP TABLE passages_fts; DROP TABLE passages;")
                .unwrap();
            plain.execute("PRAGMA user_version = 16", []).unwrap();
            let other = busy.then_some(plain);
            let store = crate::store::Store::open(&db).unwrap();
            assert_eq!(is_plaintext(&db), busy);
            assert_eq!(
                store.get(&id).unwrap().unwrap().content,
                "ci reads [redacted anthropic-key]"
            );
            drop(other);
        }
    }

    #[test]
    fn a_copy_left_by_a_stopped_encryption_is_redone_not_trusted() {
        let db = dir("crash").join("delias.db");
        let active = plaintext_store(&db);
        // Stopped between the copy and the rename: a copy with nothing in it
        // (a run that died while writing) beside the untouched store.
        std::fs::write(with_suffix(&db, ".encrypting"), b"half a copy").unwrap();
        let store = crate::store::Store::open(&db).unwrap();
        assert!(!is_plaintext(&db));
        let n: i64 = store
            .conn
            .query_row(
                "SELECT count(*) FROM memories WHERE status = 'active'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(n as usize, active.len());
        assert!(!with_suffix(&db, ".encrypting").exists());
    }

    /// On a full disk a copy left behind would keep the disk full.
    #[test]
    fn a_copy_that_could_not_be_finished_is_removed() {
        let db = dir("failed").join("delias.db");
        plaintext_store(&db);
        // Something only the check at the end refuses: a store without its
        // memories table.
        Connection::open(&db)
            .unwrap()
            .execute_batch("ALTER TABLE memories RENAME TO m;")
            .unwrap();
        let err = encrypt_in_place(&db, &Key::random().unwrap()).unwrap_err();
        assert!(format!("{err:#}").contains("no memories table"), "{err:#}");
        assert!(is_plaintext(&db));
        for suffix in ["", "-journal", "-wal", "-shm"] {
            let left = with_suffix(&db, &format!(".encrypting{suffix}"));
            assert!(!left.exists(), "{} left behind", left.display());
        }
    }

    /// `delias key show` asks for this on whatever store there is; one still
    /// under the old name is read as plaintext by everything, so encrypting
    /// it there would leave it unreadable.
    #[test]
    fn a_store_under_the_old_name_is_not_encrypted_before_it_is_moved() {
        let home = dir("old-name");
        let db = home.join(format!("{}.db", crate::rename::OLD));
        plaintext_store(&db);
        let place = Place::File(home.join("key"));
        let err = encrypt_now(&db, &place).unwrap_err().to_string();
        assert!(err.contains("delias daemon start"), "{err}");
        assert!(is_plaintext(&db));
    }

    /// A store sealed by the first version that encrypted stores (SQLCipher
    /// 4.14), opened by this build. Never make the file again: a newer build
    /// would then be compared with itself.
    #[test]
    fn a_store_sealed_by_an_earlier_version_opens_whatever_the_cipher_defaults_are() {
        let home = dir("golden");
        let db = home.join("delias.db");
        let sealed = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/encrypted.db");
        std::fs::copy(sealed, &db).unwrap();
        let hex: String = (0..32).map(|b| format!("{b:02x}")).collect();
        let place = Place::File(home.join("key"));
        place.replace(&Key::parse(&hex).unwrap()).unwrap();
        let read =
            || -> Result<String> {
                Ok(connect(&db, &place)?
                    .query_row("SELECT content FROM memories", [], |r| r.get(0))?)
            };
        assert_eq!(read().unwrap(), "Readable by every later version.");
        // A library whose defaults moved on, stood in for by one whose
        // defaults are an older version's. The default is the whole process's,
        // and every store the other tests open names its version too.
        let set = |version: u8| {
            Connection::open_in_memory()
                .unwrap()
                .execute_batch(&format!("PRAGMA cipher_default_compatibility = {version};"))
                .unwrap();
        };
        set(3);
        let (old, new) = (read(), {
            let db = home.join("new.db");
            plaintext_store(&db);
            encrypt_in_place(&db, &Key::parse(&hex).unwrap()).map(|_| db)
        });
        set(4);
        assert_eq!(old.unwrap(), "Readable by every later version.");
        assert!(opens(&new.unwrap(), &Key::parse(&hex).unwrap()));
    }

    #[test]
    fn a_store_another_process_holds_open_is_left_as_it_is_until_later() {
        let db = dir("busy").join("delias.db");
        let active = plaintext_store(&db);
        let other = Connection::open(&db).unwrap();
        other
            .query_row("SELECT count(*) FROM memories", [], |_| Ok(()))
            .unwrap();
        let store = crate::store::Store::open(&db).unwrap();
        assert!(is_plaintext(&db), "encrypted under another reader");
        drop(store);
        drop(other);
        let store = crate::store::Store::open(&db).unwrap();
        assert!(!is_plaintext(&db));
        let n: i64 = store
            .conn
            .query_row(
                "SELECT count(*) FROM memories WHERE status = 'active'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(n as usize, active.len());
    }

    #[test]
    fn a_copy_that_lost_a_row_or_renumbered_one_is_refused() {
        let db = dir("check").join("delias.db");
        plaintext_store(&db);
        let key = Key::random().unwrap();
        let copy = |name: &str, tamper: &str| {
            let tmp = with_suffix(&db, name);
            let plain = Connection::open(&db).unwrap();
            plain
                .execute(
                    "ATTACH DATABASE ?1 AS enc KEY ?2",
                    [tmp.to_string_lossy().as_ref(), key.sql().as_str()],
                )
                .unwrap();
            plain.execute_batch(&cipher("enc.")).unwrap();
            plain
                .query_row("SELECT sqlcipher_export('enc')", [], |_| Ok(()))
                .unwrap();
            plain.execute_batch(tamper).unwrap();
            drop(plain);
            check_copy(&db, &tmp, &key)
        };
        copy(".same", "").unwrap();
        let lost = copy(
            ".lost",
            "DELETE FROM enc.jobs; DELETE FROM enc.memories WHERE rowid = (SELECT max(rowid) FROM enc.memories);",
        );
        assert!(format!("{:#}", lost.unwrap_err()).contains("rows"));
        let moved = copy(
            ".moved",
            "UPDATE enc.memories SET rowid = rowid + 100000 WHERE rowid = (SELECT max(rowid) FROM enc.memories);",
        );
        assert!(format!("{:#}", moved.unwrap_err()).contains("row number"));
    }

    #[test]
    fn a_copy_checked_against_something_other_than_the_store_is_refused() {
        let db = dir("elsewhere").join("delias.db");
        plaintext_store(&db);
        let key = Key::random().unwrap();
        let tmp = with_suffix(&db, ".encrypting");
        let plain = Connection::open(&db).unwrap();
        plain
            .execute(
                "ATTACH DATABASE ?1 AS enc KEY ?2",
                [tmp.to_str().unwrap(), key.sql().as_str()],
            )
            .unwrap();
        plain.execute_batch(&cipher("enc.")).unwrap();
        plain
            .query_row("SELECT sqlcipher_export('enc')", [], |_| Ok(()))
            .unwrap();
        drop(plain);
        // What a path changed on its way to ATTACH opens: an empty database
        // that is not the store. Nothing in it to differ from, so only the
        // demand for a memories table stops the copy replacing the store.
        let other = with_suffix(&db, ".other");
        let err = check_copy(&other, &tmp, &key).unwrap_err();
        assert!(format!("{err:#}").contains("no memories table"), "{err:#}");
        check_copy(&db, &tmp, &key).unwrap();
    }

    /// Its writes would otherwise be refused, the file under it replaced.
    #[test]
    fn a_store_left_in_plaintext_is_not_encrypted_under_whoever_opened_it() {
        let home = dir("held");
        let db = home.join("delias.db");
        plaintext_store(&db);
        let place = Place::File(home.join("key"));
        let busy = Connection::open(&db).unwrap();
        busy.query_row("SELECT count(*) FROM memories", [], |_| Ok(()))
            .unwrap();
        // Opened while it could not be encrypted, and not used yet.
        let first = connect(&db, &place).unwrap();
        assert!(is_plaintext(&db));
        drop(busy);
        let second = crate::store::Store::open_keyed(&db, &place).unwrap();
        first
            .execute("INSERT INTO meta (key, value) VALUES ('saved', 'yes')", [])
            .unwrap();
        assert_eq!(second.meta_get("saved").unwrap().as_deref(), Some("yes"));
    }

    /// Only where a file name may be bytes that are not UTF-8; macOS file
    /// systems refuse such names.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_store_under_a_path_that_is_not_utf8_stays_plaintext_and_whole() {
        use std::os::unix::ffi::OsStrExt;
        // Made under a plain name and then renamed: the helper that makes it
        // passes paths as text itself.
        let made = dir("not-utf8");
        let active = plaintext_store(&made.join("delias.db"));
        let home = made.join(std::ffi::OsStr::from_bytes(b"store-\xff"));
        let db = home.join("delias.db");
        std::fs::create_dir(&home).unwrap();
        std::fs::rename(made.join("delias.db"), &db).unwrap();
        // The name the path turns into as text, existing too: that is what
        // lets an ATTACH of the altered path open an empty database rather
        // than fail.
        std::fs::create_dir(made.join(home.file_name().unwrap().to_string_lossy().as_ref()))
            .unwrap();
        let size = std::fs::metadata(&db).unwrap().len();
        let store = crate::store::Store::open(&db).unwrap();
        assert!(is_plaintext(&db), "encrypted through an altered path");
        assert!(std::fs::metadata(&db).unwrap().len() >= size);
        let n: i64 = store
            .conn
            .query_row(
                "SELECT count(*) FROM memories WHERE status = 'active'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(n as usize, active.len());
    }

    /// A stand-in for the Keychain tool: a shell script with `body`.
    #[cfg(target_os = "macos")]
    fn stand_in(name: &str, body: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let script = dir(name).join("security");
        std::fs::write(&script, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        keychain::STAND_IN.with(|s| *s.borrow_mut() = Some(script.clone()));
        script
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_keychain_that_does_not_answer_is_given_up_on_and_its_tool_killed() {
        let pid = dir("kc-hang").join("pid");
        stand_in(
            "kc-hang",
            &format!("echo $$ > '{}'\nexec sleep 30", pid.display()),
        );
        for attempt in [
            keychain::get("acct").map(|_| ()),
            keychain::set("acct", &Key::random().unwrap().hex()),
        ] {
            let started = std::time::Instant::now();
            let err = format!("{:#}", attempt.unwrap_err());
            assert!(started.elapsed() < std::time::Duration::from_secs(5));
            assert!(
                err.contains("probably locked") && err.contains("unlock-keychain"),
                "{err}"
            );
        }
        // Killed and reaped: no process of that number is left.
        let pid: i32 = std::fs::read_to_string(&pid)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        assert_ne!(unsafe { libc::kill(pid, 0) }, 0);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_keychain_that_cannot_ask_for_its_password_says_so() {
        stand_in(
            "kc-ssh",
            "echo 'security: SecKeychainSearchCopyNext: User interaction is not allowed.' >&2\nexit 36",
        );
        let err = format!("{:#}", keychain::get("acct").unwrap_err());
        assert!(err.contains("cannot show the dialog"), "{err}");
        stand_in("kc-none", "exit 44");
        assert!(keychain::get("acct").unwrap().is_none());
        stand_in("kc-some", "echo abc");
        assert_eq!(keychain::get("acct").unwrap().as_deref(), Some("abc"));
    }

    #[test]
    fn a_wrong_or_missing_key_says_how_to_restore_it() {
        let db = dir("wrong").join("t.db");
        crate::store::Store::open(&db).unwrap();
        let place = Place::for_store(&db).unwrap();
        let right = place.load().unwrap().unwrap();
        place.replace(&Key::random().unwrap()).unwrap();
        let err = format!("{:#}", crate::store::Store::open(&db).err().unwrap());
        assert!(
            err.contains("does not open it") && err.contains("delias key restore"),
            "{err}"
        );
        let Place::File(file) = &place else { panic!() };
        std::fs::remove_file(file).unwrap();
        let err = format!("{:#}", crate::store::Store::open(&db).err().unwrap());
        assert!(
            err.contains("key is not in") && err.contains("delias key restore"),
            "{err}"
        );
        // The missing key was not quietly replaced by a new one.
        assert!(!file.exists());
        place.replace(&right).unwrap();
        crate::store::Store::open(&db).unwrap();
    }
}

//! The store is encrypted at rest: every page of the database file, the search
//! index and the vectors included, so a copy of the data directory (a backup,
//! a synced folder, a disk image) does not reveal memory.
//!
//! Each store has its own random 256-bit key, kept apart from the data
//! directory: in the login Keychain on macOS, in a file under `delias/keys` in
//! `os::config_dir` elsewhere, or wherever `DELIAS_KEY_FILE` says. `connect` is
//! the one way any process opens a store; it fetches the key, and makes one for
//! a new store.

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
        getrandom::fill(&mut bytes).context("reading random bytes for the store's key")?;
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
        if let Some(file) = std::env::var_os("DELIAS_KEY_FILE").map(PathBuf::from) {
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
        let base = crate::os::config_dir().context(
            "there is no home or config directory to keep the store's key in: \
             give the full path of a file for it in DELIAS_KEY_FILE",
        )?;
        Ok(Self::File(keys_in(&base.join("delias"), &dir)))
    }

    pub fn load(&self) -> Result<Option<Key>> {
        let text = match self {
            Self::File(path) => match crate::os::read_text(path) {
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
    crate::os::real(dir).unwrap_or_else(|_| dir.to_path_buf())
}

/// The directory `path` is in, `.` for a bare name.
fn dir_of(path: &Path) -> &Path {
    match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    }
}

/// Make a name just put into `dir` survive a power cut. Some file systems
/// refuse this for a directory, and Windows opens none; what was written is
/// there all the same.
fn flush_dir(dir: &Path) {
    if cfg!(unix)
        && let Err(e) = std::fs::File::open(dir).and_then(|d| d.sync_all())
    {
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
    let mut file =
        crate::os::private_file(&tmp).with_context(|| format!("writing {}", tmp.display()))?;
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

/// Refuse the store at `path` if it is not encrypted: only a development
/// build from before the first release wrote one. It is not opened, so
/// nothing is written to it, and no key is made for it.
pub fn refuse_plaintext(path: &Path) -> Result<()> {
    if is_plaintext(path) {
        bail!(
            "{}: this store is not encrypted, so it was written by a development build from \
             before the first release; open it once with a build of commit dfddde3, then try \
             again",
            path.display()
        );
    }
    Ok(())
}

/// Open the store at `path`, its key from `place`. A new store gets a new key.
pub fn connect(path: &Path, place: &Place) -> Result<Connection> {
    cipher_ready();
    if path == Path::new(":memory:") {
        return Ok(Connection::open(path)?);
    }
    refuse_plaintext(path)?;
    let fresh = std::fs::metadata(path).map_or(true, |m| m.len() == 0);
    if !fresh {
        let key = place.load()?.with_context(|| {
            format!(
                "{} is encrypted, and its key is not in {place}. {RESTORE}",
                path.display()
            )
        })?;
        return open_with(path, &key, place);
    }
    let (_lock, key) = locked_key(path, place)?;
    open_with(path, &key, place)
}

/// The store's file itself, at the end of the links from `path`, made yet or not.
fn own_file(path: &Path) -> PathBuf {
    // A `..` in one is of the folder it is in, which can be behind a link too.
    let next = |at: &PathBuf| Some(store_dir(at).join(std::fs::read_link(at).ok()?));
    // Links in a ring have no end: Linux gives up after as many.
    let links = std::iter::successors(Some(path.into()), next).take(40);
    crate::os::real(path).unwrap_or_else(|_| links.last().unwrap_or_default())
}

/// The store directory's lock, held while it lives, and the store's key,
/// made now if there is none. Making a key happens once, by one process: a
/// daemon and a command started together would otherwise each make their
/// own key, and only one of them can be kept.
/// The directory is the real file's, so every link to a store takes one lock.
fn locked_key(path: &Path, place: &Place) -> Result<(std::fs::File, Key)> {
    let dir = store_dir(&own_file(path));
    let lock = crate::os::lock_dir(&dir).with_context(|| format!("opening {}", dir.display()))?;
    let key = match place.load()? {
        Some(key) => key,
        None => place.create(Key::random()?)?,
    };
    Ok((lock, key))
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
    // On Windows SQLite names its log after the link it is given: through two
    // links a store would have two, and neither would show what is in the other.
    let conn = Connection::open(own_file(path))?;
    conn.execute_batch(&format!("PRAGMA key = \"{}\"; {CIPHER}", key.sql()))?;
    Ok(conn)
}

/// How every page is sealed: AES-256-CBC with a fresh IV per page, and no per-page HMAC.
/// A recall reads every vector in view, one page per row, and the HMAC was
/// most of what that cost: with it (SHA-512 or SHA-256) recall p95 on 50,000
/// memories was 57 or 48 ms against a 50 ms budget, without it 36, against
/// 31 unencrypted. Larger pages are
/// worse, not better: each row read decrypts a whole page.
///
/// The version is named because the file does not say which one sealed it: a
/// build with a later cipher library would try its own defaults and find no
/// store readable. `tests/fixtures/encrypted.db` holds later builds to it.
///
/// Known limit: someone who can write the file can alter pages or put back
/// older copies of them, page by page, undetected. What this is for is that
/// a copy cannot be read.
const CIPHER: &str = "PRAGMA cipher_compatibility = 4; PRAGMA cipher_use_hmac = OFF;";

/// Whether `key` opens the encrypted store at `path`.
pub fn opens(path: &Path, key: &Key) -> bool {
    keyed(path, key).is_ok_and(|c| {
        c.query_row("SELECT count(*) FROM sqlite_master", [], |_| Ok(()))
            .is_ok()
    })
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
    fn security() -> Result<(PathBuf, Duration)> {
        Ok((PathBuf::from("/usr/bin/security"), DEADLINE))
    }

    // Tests name a stand-in and its deadline per thread, and without one get
    // none: the real tool is never run from a test.
    #[cfg(test)]
    thread_local! {
        pub static STAND_IN: std::cell::RefCell<Option<(PathBuf, Duration)>> =
            const { std::cell::RefCell::new(None) };
    }

    #[cfg(test)]
    fn security() -> Result<(PathBuf, Duration)> {
        STAND_IN
            .with(|s| s.borrow().clone())
            .context("no Keychain in tests")
    }

    /// How long the tool may take. A locked login Keychain makes it wait on
    /// an unlock dialog, for minutes or for ever when no one is at the
    /// screen, and every hook would wait behind it.
    #[cfg(not(test))]
    const DEADLINE: Duration = Duration::from_secs(5);

    /// What to do about a Keychain that stays locked.
    const UNLOCK: &str = "Unlock it (log in at the Mac, or run `security unlock-keychain` \
                          in a terminal) and try again";

    /// Run the tool with `args`, `input` on its standard input, and give up
    /// at the deadline: the tool is killed and reaped, and the error says the
    /// Keychain is probably locked.
    fn run(args: &[&std::ffi::OsStr], input: Option<&str>) -> Result<Output> {
        let (tool, deadline) = security()?;
        let mut child = Command::new(tool)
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
            if start.elapsed() >= deadline {
                child.kill().ok();
                child.wait().ok();
                bail!(
                    "the login Keychain did not answer within {} s; it is probably locked \
                     and waiting for its password. {UNLOCK}",
                    deadline.as_secs_f32()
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
        crate::os::link(a.parent().unwrap(), &link).unwrap();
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

    /// Two homes linking to one store take one lock, that of the directory of
    /// the file the links end at: two keys made at once would leave one process
    /// writing to a store no one can open with the key kept.
    #[test]
    fn a_new_store_behind_two_links_is_made_by_one_of_them_at_a_time() {
        new_store_behind_two_links(false);
        new_store_behind_two_links(true);
    }

    fn new_store_behind_two_links(empty_file_there: bool) {
        let shared = dir("two-links-target");
        let real = shared.join("real.db");
        if empty_file_there {
            std::fs::File::create(&real).unwrap();
        }
        let place = Place::File(shared.join("key"));
        let [a, b] = ["two-links-a", "two-links-b"].map(|name| {
            let link = dir(name).join("delias.db");
            crate::os::link(&real, link.with_file_name("next.db")).unwrap();
            crate::os::link("next.db", &link).unwrap();
            link
        });
        let open = |link: &Path| crate::store::Store::open_keyed(link, &place).unwrap();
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
            let size = std::fs::metadata(&real).ok().map(|m| m.len());
            assert_eq!(size, empty_file_there.then_some(0), "file was touched");
            drop(lock);
            opening.join().unwrap()
        });
        assert!(!is_plaintext(&real));
        let mut through_a = open(&a);
        let note = |n: &str| crate::store::NewMemory::new(format!("postgres replica {n}"));
        through_a.insert(note("seen from a")).unwrap();
        through_b.insert(note("seen from b")).unwrap();
        for store in [&through_a, &through_b] {
            assert_eq!(found(store, "replica").len(), 2);
        }
        assert_eq!(std::fs::read_link(&a).unwrap(), Path::new("next.db"));
    }

    #[test]
    fn a_link_in_a_linked_folder_leads_on_from_where_the_folder_is() {
        let base = dir("linked");
        let there = base.join("disk").join("data");
        std::fs::create_dir_all(&there).unwrap();
        let to = Path::new("..").join("real.db");
        crate::os::link(to, there.join("delias.db")).unwrap();
        crate::os::link(&there, base.join("home")).unwrap();
        let file = own_file(&base.join("home").join("delias.db"));
        assert_eq!(store_dir(&file), store_dir(&base.join("disk").join("x")));
    }

    #[test]
    fn a_store_that_links_to_itself_is_an_error() {
        let ring = dir("ring").join("delias.db");
        crate::os::link("delias.db", &ring).unwrap();
        let place = Place::File(ring.with_file_name("key"));
        assert!(connect(&ring, &place).is_err());
    }

    /// Such as one on a disk that is not connected.
    #[test]
    fn a_link_to_a_folder_that_is_not_there_is_an_error_that_names_it() {
        let link = dir("gone").join("delias.db");
        let gone = link.with_file_name("disk");
        crate::os::link(gone.join("delias.db"), &link).unwrap();
        let err = connect(&link, &Place::File(link.with_file_name("key"))).unwrap_err();
        let gone = gone.display().to_string();
        assert!(format!("{err:#}").contains(&gone), "{err:#}");
    }

    /// A store a development build left unencrypted is refused as it is: not
    /// opened, not written to, no key made for it, and not taken for a store
    /// whose key is wrong.
    #[test]
    fn a_store_that_is_not_encrypted_is_refused_untouched() {
        let db = dir("plain").join("delias.db");
        let plain = Connection::open(&db).unwrap();
        plain
            .execute_batch("PRAGMA journal_mode = WAL; CREATE TABLE memories (id TEXT);")
            .unwrap();
        drop(plain);
        assert!(is_plaintext(&db));
        let before = std::fs::read(&db).unwrap();
        let place = Place::for_store(&db).unwrap();
        let err = format!("{:#}", crate::store::Store::open(&db).err().unwrap());
        assert!(
            err.contains("not encrypted")
                && err.contains("development build from before the first release")
                && err.contains("dfddde3")
                && !err.contains("key restore"),
            "{err}"
        );
        assert!(
            std::fs::read(&db).unwrap() == before,
            "the store was written"
        );
        assert!(place.load().unwrap().is_none(), "a key was made for it");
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
            crate::store::Store::open_keyed(&db, &place).map(|store| {
                drop(store);
                db
            })
        });
        set(4);
        assert_eq!(old.unwrap(), "Readable by every later version.");
        assert!(opens(&new.unwrap(), &Key::parse(&hex).unwrap()));
    }

    /// A stand-in for the Keychain tool: a shell script with `body`,
    /// given up on after `secs`.
    #[cfg(target_os = "macos")]
    fn stand_in(name: &str, secs: u64, body: &str) {
        use std::os::unix::fs::PermissionsExt;
        let script = dir(name).join("security");
        std::fs::write(&script, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let deadline = std::time::Duration::from_secs(secs);
        keychain::STAND_IN.with(|s| *s.borrow_mut() = Some((script, deadline)));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_keychain_that_does_not_answer_is_given_up_on_and_its_tool_killed() {
        let pid = dir("kc-hang").join("pid");
        stand_in(
            "kc-hang",
            2,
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
        // These answer, so the deadline is only there to end a broken run: a
        // script can take over 2 s to start on a busy machine.
        stand_in(
            "kc-ssh",
            60,
            "echo 'security: SecKeychainSearchCopyNext: User interaction is not allowed.' >&2\nexit 36",
        );
        let err = format!("{:#}", keychain::get("acct").unwrap_err());
        assert!(err.contains("cannot show the dialog"), "{err}");
        stand_in("kc-none", 60, "exit 44");
        assert!(keychain::get("acct").unwrap().is_none());
        stand_in("kc-some", 60, "echo abc");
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

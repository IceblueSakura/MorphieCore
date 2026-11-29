//! Private single-process index. Bytes live at the bound Provider, never in SQLite.
use crate::credential::storage::fs::{Directory, FileLock};
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicUsize, Ordering},
    },
    time::{SystemTime, UNIX_EPOCH},
};
use tokio::sync::{OwnedRwLockReadGuard, OwnedRwLockWriteGuard, RwLock};

const DB: &str = "index.sqlite3";
const CAPACITY: usize = 4096;

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum Error {
    #[error("file index unavailable")]
    Storage,
    #[error("file not found")]
    Missing,
    #[error("file in use")]
    Busy,
    #[error("file index full")]
    Capacity,
}
impl From<rusqlite::Error> for Error {
    fn from(_: rusqlite::Error) -> Self {
        Self::Storage
    }
}

#[derive(Clone)]
pub struct FileIndex {
    inner: Arc<Inner>,
}
struct Inner {
    state: Mutex<State>,
    _lock: FileLock,
    directory: PathBuf,
    pending: Arc<AtomicUsize>,
}
struct State {
    connection: Connection,
    leases: BTreeMap<String, Weak<RwLock<()>>>,
}

pub struct Key {
    pub id: String,
    pub owner: Arc<str>,
    pub scope: [u8; 32],
}
pub struct Record {
    pub id: String,
    pub upstream: String,
    pub name: String,
    pub bytes: u64,
    pub created: u64,
    pub expires: u64,
    pub processed: bool,
    deleting: bool,
}
impl Record {
    pub fn new(
        id: String,
        upstream: String,
        name: String,
        bytes: u64,
        created: u64,
        expires: u64,
        processed: bool,
    ) -> Self {
        Self {
            id,
            upstream,
            name,
            bytes,
            created,
            expires,
            processed,
            deleting: false,
        }
    }
}
pub struct Reservation(Arc<AtomicUsize>);
impl Drop for Reservation {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}
pub struct UseLease {
    pub record: Record,
    _lease: OwnedRwLockReadGuard<()>,
}
pub struct DeleteLease {
    pub record: Record,
    pub reconcile: bool,
    _lease: OwnedRwLockWriteGuard<()>,
}

fn now() -> Result<u64, Error> {
    Ok(SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| Error::Storage)?
        .as_secs())
}
fn integer(value: u64) -> Result<i64, Error> {
    i64::try_from(value).map_err(|_| Error::Storage)
}
fn positive(value: i64) -> rusqlite::Result<u64> {
    u64::try_from(value).map_err(|_| rusqlite::Error::InvalidQuery)
}
pub fn public_id(value: &str) -> bool {
    value.strip_prefix("file-mc_").is_some_and(|suffix| {
        suffix.len() == 32
            && suffix
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}

impl FileIndex {
    pub fn validate_path(path: &Path) -> Result<(), Error> {
        match path.symlink_metadata() {
            Ok(meta) if meta.is_dir() && !meta.is_symlink() => {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    if meta.permissions().mode() & 0o077 != 0 {
                        return Err(Error::Storage);
                    }
                }
                let directory = Directory::open(path).map_err(|_| Error::Storage)?;
                check_files(&directory)
            }
            Err(e)
                if e.kind() == std::io::ErrorKind::NotFound
                    && path
                        .parent()
                        .filter(|p| !p.as_os_str().is_empty())
                        .unwrap_or(Path::new("."))
                        .is_dir() =>
            {
                Ok(())
            }
            _ => Err(Error::Storage),
        }
    }
    pub fn open(path: &Path) -> Result<Self, Error> {
        Self::validate_path(path)?;
        let directory = Directory::open(path).map_err(|_| Error::Storage)?;
        Self::validate_path(path)?;
        let lock = directory.lock("index.lock").map_err(|_| Error::Storage)?;
        if directory
            .metadata(DB)
            .map_err(|_| Error::Storage)?
            .is_none()
        {
            directory
                .write(DB, &[], || Ok(()))
                .map_err(|_| Error::Storage)?;
        }
        let connection = Connection::open_with_flags(
            path.join(DB),
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )?;
        connection.execute_batch(
            "
            PRAGMA trusted_schema=OFF;
            PRAGMA journal_mode=DELETE;
            PRAGMA synchronous=FULL;
            CREATE TABLE IF NOT EXISTS files (
                id TEXT PRIMARY KEY, owner TEXT NOT NULL, scope BLOB NOT NULL,
                upstream TEXT NOT NULL, name TEXT NOT NULL, bytes INTEGER NOT NULL,
                created INTEGER NOT NULL, expires INTEGER NOT NULL,
                processed INTEGER NOT NULL CHECK (processed IN (0,1)),
                deleting INTEGER NOT NULL DEFAULT 0 CHECK (deleting IN (0,1))
            ) STRICT;",
        )?;
        Ok(Self {
            inner: Arc::new(Inner {
                state: Mutex::new(State {
                    connection,
                    leases: BTreeMap::new(),
                }),
                _lock: lock,
                directory: path.to_owned(),
                pending: Arc::default(),
            }),
        })
    }
    pub fn directory(&self) -> &Path {
        &self.inner.directory
    }

    async fn transaction<T: Send + 'static>(
        &self,
        operation: impl FnOnce(&mut State) -> Result<T, Error> + Send + 'static,
    ) -> Result<T, Error> {
        let inner = self.inner.clone();
        tokio::task::spawn_blocking(move || {
            let mut state = inner.state.lock().map_err(|_| Error::Storage)?;
            operation(&mut state)
        })
        .await
        .map_err(|_| Error::Storage)?
    }
    pub async fn reserve(&self) -> Result<Reservation, Error> {
        let pending = self.inner.pending.clone();
        self.transaction(move |state| {
            state
                .connection
                .execute("DELETE FROM files WHERE expires <= ?1", [integer(now()?)?])?;
            let count: i64 =
                state
                    .connection
                    .query_row("SELECT count(*) FROM files", [], |row| row.get(0))?;
            if usize::try_from(count)
                .map_err(|_| Error::Storage)?
                .saturating_add(pending.load(Ordering::SeqCst))
                >= CAPACITY
            {
                return Err(Error::Capacity);
            }
            pending.fetch_add(1, Ordering::SeqCst);
            Ok(Reservation(pending))
        })
        .await
    }
    pub async fn insert(
        &self,
        key: Key,
        record: Record,
        reservation: Reservation,
    ) -> Result<Record, Error> {
        self.transaction(move |state| {
            let _reservation = reservation;
            if key.id != record.id || record.expires <= now()? { return Err(Error::Storage); }
            state.connection.execute(
                "INSERT INTO files(id,owner,scope,upstream,name,bytes,created,expires,processed) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)",
                params![key.id,key.owner.as_ref(),key.scope.as_slice(),record.upstream,record.name,
                    integer(record.bytes)?,integer(record.created)?,integer(record.expires)?,record.processed],
            )?;
            Ok(record)
        }).await
    }
    pub async fn get(&self, key: Key) -> Result<Record, Error> {
        self.transaction(move |state| state.get(&key, false)).await
    }
    pub async fn use_file(&self, key: Key) -> Result<UseLease, Error> {
        self.transaction(move |state| {
            let record = state.get(&key, false)?;
            let lease = state
                .lease(&key.id)
                .try_read_owned()
                .map_err(|_| Error::Busy)?;
            Ok(UseLease {
                record,
                _lease: lease,
            })
        })
        .await
    }
    pub async fn begin_delete(&self, key: Key) -> Result<DeleteLease, Error> {
        self.transaction(move |state| {
            let record = state.get(&key, true)?;
            let lease = state
                .lease(&key.id)
                .try_write_owned()
                .map_err(|_| Error::Busy)?;
            if !record.deleting {
                state
                    .connection
                    .execute("UPDATE files SET deleting=1 WHERE id=?1", [&key.id])?;
            }
            Ok(DeleteLease {
                reconcile: record.deleting,
                record,
                _lease: lease,
            })
        })
        .await
    }
    pub async fn finish_delete(&self, lease: DeleteLease) -> Result<String, Error> {
        self.transaction(move |state| {
            state.connection.execute(
                "DELETE FROM files WHERE id=?1 AND deleting=1",
                [&lease.record.id],
            )?;
            Ok(lease.record.id)
        })
        .await
    }
}

fn check_files(directory: &Directory) -> Result<(), Error> {
    directory
        .metadata("index.lock")
        .map_err(|_| Error::Storage)?;
    directory.metadata(DB).map_err(|_| Error::Storage)?;
    directory
        .metadata("index.sqlite3-journal")
        .map_err(|_| Error::Storage)?;
    Ok(())
}
impl State {
    fn get(&self, key: &Key, include_deleting: bool) -> Result<Record, Error> {
        self.connection
            .query_row(
                "SELECT id,upstream,name,bytes,created,expires,processed,deleting FROM files
             WHERE id=?1 AND owner=?2 AND scope=?3 AND expires>?4 AND (deleting=0 OR ?5)",
                params![
                    key.id,
                    key.owner.as_ref(),
                    key.scope.as_slice(),
                    integer(now()?)?,
                    include_deleting
                ],
                |row| {
                    Ok(Record {
                        id: row.get(0)?,
                        upstream: row.get(1)?,
                        name: row.get(2)?,
                        bytes: positive(row.get(3)?)?,
                        created: positive(row.get(4)?)?,
                        expires: positive(row.get(5)?)?,
                        processed: row.get(6)?,
                        deleting: row.get(7)?,
                    })
                },
            )
            .optional()?
            .ok_or(Error::Missing)
    }
    fn lease(&mut self, id: &str) -> Arc<RwLock<()>> {
        self.leases.retain(|_, lock| lock.strong_count() > 0);
        if let Some(lock) = self.leases.get(id).and_then(Weak::upgrade) {
            return lock;
        }
        let lock = Arc::new(RwLock::new(()));
        self.leases.insert(id.into(), Arc::downgrade(&lock));
        lock
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn persisted_scope_and_delete_intent_survive_reopen() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("private-files");
        let id = "file-mc_0123456789abcdef0123456789abcdef";
        let key = |scope, owner: &str| Key {
            id: id.into(),
            scope: [scope; 32],
            owner: owner.into(),
        };
        FileIndex::validate_path(&path).unwrap();
        assert!(!path.exists());
        let index = FileIndex::open(&path).unwrap();
        assert!(FileIndex::open(&path).is_err());
        let reservation = index.reserve().await.unwrap();
        let created = now().unwrap();
        index
            .insert(
                key(1, "agent"),
                Record::new(
                    id.into(),
                    "file-native".into(),
                    "image.png".into(),
                    32,
                    created,
                    created + 3600,
                    true,
                ),
                reservation,
            )
            .await
            .unwrap();
        drop(index);

        let index = FileIndex::open(&path).unwrap();
        assert_eq!(
            index.get(key(1, "agent")).await.unwrap().upstream,
            "file-native"
        );
        assert!(matches!(
            index.get(key(2, "agent")).await,
            Err(Error::Missing)
        ));
        assert!(matches!(
            index.get(key(1, "other")).await,
            Err(Error::Missing)
        ));
        drop(index.begin_delete(key(1, "agent")).await.unwrap());
        drop(index);

        let index = FileIndex::open(&path).unwrap();
        assert!(matches!(
            index.use_file(key(1, "agent")).await,
            Err(Error::Missing)
        ));
        let lease = index.begin_delete(key(1, "agent")).await.unwrap();
        assert!(lease.reconcile);
        assert_eq!(index.finish_delete(lease).await.unwrap(), id);
        assert!(matches!(
            index.get(key(1, "agent")).await,
            Err(Error::Missing)
        ));
    }
}

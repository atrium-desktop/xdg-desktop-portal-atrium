//! ScreenCast persist/restore tokens (ADR-0328).
//!
//! The ScreenCast contract lets a client skip the source selection UI on
//! later sessions by presenting a `restore_token` the backend issued
//! earlier. Persistence modes follow the freedesktop specification:
//!
//! - [`PERSIST_MODE_NONE`] (`0`): no persistence.
//! - [`PERSIST_MODE_APPLICATION`] (`1`, while the application is running):
//!   tokens live in memory only, keyed by the caller's D-Bus unique name;
//!   the daemon's `NameOwnerChanged` watcher drops them when that name
//!   vanishes. Supports `Desktop`, `Output`, `Workspace`, and exact live
//!   `Window` selections.
//! - [`PERSIST_MODE_REVOKABLE`] (`2`, until explicitly revoked): tokens live
//!   on disk at `$XDG_DATA_HOME/atrium-portal/screencast-restore.json`
//!   (directory `0700`, file `0600`, atomic temp+rename through
//!   [`crate::atomic::write_atomic`]). Supports `Desktop`, `Output`, and
//!   `Workspace` selections only — `Window` captures are structurally
//!   rejected from disk storage (`[INV-PERSIST-02]`).
//!
//! Tokens are 128-bit random hex, opaque to clients. Each persisted entry
//! carries a separate public `grant_id` so management APIs can list and
//! revoke grants without ever exposing raw `restore_token` secrets
//! (`[INV-PERSIST-04]`). Validation is fail-closed: an unknown token, an
//! `app_id` mismatch, a corrupt or unsupported-version store file, or a
//! selection the compositor can no longer serve degrades to the normal
//! interactive Vista selection (`[INV-PERSIST-06]`).

use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use rand::RngCore as _;

/// Freedesktop `org.freedesktop.portal.ScreenCast` persistence modes.
pub(crate) const PERSIST_MODE_NONE: u32 = 0;
/// Permissions persist while the application is running (in-memory only).
pub(crate) const PERSIST_MODE_APPLICATION: u32 = 1;
/// Permissions persist until explicitly revoked (on-disk).
pub(crate) const PERSIST_MODE_REVOKABLE: u32 = 2;

/// The on-disk store file inside the data directory.
const STORE_FILE: &str = "screencast-restore.json";
/// Refuse to read a store larger than this; it is corrupt or hostile.
const MAX_STORE_BYTES: u64 = 1024 * 1024;
/// Bounds on retained tokens; the oldest are evicted first.
const MAX_DISK_TOKENS: usize = 64;
const MAX_MEMORY_TOKENS_PER_OWNER: usize = 16;
/// The store file schema this daemon reads and writes (v2 fixes the
/// pre-ADR-0328 mode 1/2 inversion and adds `grant_id`, timestamps, and
/// `Workspace` sources).
const STORE_VERSION: u32 = 2;

/// A persistable capture selection.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(crate) enum StoredSource {
    /// The whole desktop.
    Desktop,
    /// One connector-named output.
    Output { connector: String },
    /// One workspace addressed by connector plus optional label and 0-based
    /// index fallback.
    Workspace {
        connector: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        index: usize,
    },
    /// One live window addressed by its exact compositor `WindowId`.
    /// Structurally forbidden in [`PERSIST_MODE_REVOKABLE`] (disk storage).
    Window { window: u64 },
}

impl StoredSource {
    /// Whether this source may be stored on disk across restarts.
    pub(crate) fn is_disk_persistable(&self) -> bool {
        !matches!(self, Self::Window { .. })
    }

    /// Coarse source type string for management UIs.
    pub(crate) fn kind_name(&self) -> &'static str {
        match self {
            Self::Desktop => "desktop",
            Self::Output { .. } => "output",
            Self::Workspace { .. } => "workspace",
            Self::Window { .. } => "window",
        }
    }

    /// Human-readable target label for management UIs.
    pub(crate) fn target_label(&self) -> String {
        match self {
            Self::Desktop => "Entire desktop".to_string(),
            Self::Output { connector } => connector.clone(),
            Self::Workspace {
                connector,
                label: Some(label),
                ..
            } => format!("{connector} · {label}"),
            Self::Workspace {
                connector, index, ..
            } => format!("{connector} · Workspace {}", index + 1),
            Self::Window { window } => format!("Window #{window}"),
        }
    }
}

/// The selection a token restores, bound to the application it was issued
/// for.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct StoredSelection {
    pub(crate) app_id: String,
    pub(crate) source: StoredSource,
    pub(crate) cursor_mode: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct StoredEntry {
    grant_id: String,
    token: String,
    created_at: u64,
    last_used_at: u64,
    #[serde(flatten)]
    selection: StoredSelection,
}

/// Public metadata of one persisted grant (the raw `token` is retained only
/// for internal active-session matching and must never cross D-Bus).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PersistedGrantRecord {
    pub(crate) grant_id: String,
    pub(crate) token: String,
    pub(crate) app_id: String,
    pub(crate) source_type: &'static str,
    pub(crate) target_label: String,
    pub(crate) created_at: u64,
    pub(crate) last_used_at: u64,
}

#[derive(Debug, serde::Serialize, serde::Deserialize)]
struct DiskStore {
    version: u32,
    tokens: Vec<StoredEntry>,
}

/// The restore-token store: mode-2 tokens on disk, mode-1 tokens in memory
/// keyed by the caller's D-Bus unique name.
pub(crate) struct RestoreStore {
    data_dir: Option<PathBuf>,
    disk: Vec<StoredEntry>,
    memory: HashMap<String, Vec<StoredEntry>>,
}

impl RestoreStore {
    /// Load the store rooted at `data_dir` (`$XDG_DATA_HOME/atrium-portal`,
    /// `None` when no data directory exists). A missing file is an empty
    /// store; a corrupt, pre-v2, or unreadable one fails closed to empty
    /// and is replaced by the next write.
    pub(crate) fn load(data_dir: Option<PathBuf>) -> Self {
        let disk = data_dir
            .as_ref()
            .and_then(|dir| read_store(&dir.join(STORE_FILE)))
            .unwrap_or_default()
            .into_iter()
            .filter(|entry| entry.selection.source.is_disk_persistable())
            .collect();
        Self {
            data_dir,
            disk,
            memory: HashMap::new(),
        }
    }

    /// Issue a fresh token for `selection`.
    ///
    /// - [`PERSIST_MODE_APPLICATION`] (`1`): records the token in memory
    ///   under `owner` (the caller's D-Bus unique name).
    /// - [`PERSIST_MODE_REVOKABLE`] (`2`): appends to the disk store (refusing
    ///   non-disk-persistable sources such as `Window`).
    ///
    /// Returns `None` when the grant cannot be honored — the caller then
    /// reports the reduction to `persist_mode = 0`.
    pub(crate) fn issue(
        &mut self,
        mode: u32,
        owner: &str,
        selection: StoredSelection,
    ) -> Option<String> {
        let now = unix_now_secs();
        let token = random_hex_128();
        let entry = StoredEntry {
            grant_id: random_hex_128(),
            token: token.clone(),
            created_at: now,
            last_used_at: now,
            selection,
        };
        match mode {
            PERSIST_MODE_APPLICATION => {
                if owner.is_empty() {
                    return None;
                }
                let entries = self.memory.entry(owner.to_string()).or_default();
                entries.push(entry);
                if entries.len() > MAX_MEMORY_TOKENS_PER_OWNER {
                    let overflow = entries.len() - MAX_MEMORY_TOKENS_PER_OWNER;
                    entries.drain(..overflow);
                }
            }
            PERSIST_MODE_REVOKABLE => {
                if !entry.selection.source.is_disk_persistable() {
                    return None;
                }
                self.data_dir.as_ref()?;
                self.disk.push(entry);
                if self.disk.len() > MAX_DISK_TOKENS {
                    let overflow = self.disk.len() - MAX_DISK_TOKENS;
                    self.disk.drain(..overflow);
                }
                if let Err(error) = self.write_disk() {
                    log::warn!("portal: could not persist the screencast restore store: {error}");
                }
            }
            _ => return None,
        }
        Some(token)
    }

    /// Resolve a token presented by `app_id`. Mode-1 tokens must match
    /// `owner` (the caller's D-Bus unique name) in addition to `app_id`, so
    /// another connection of the application cannot hijack the in-memory
    /// grant. Mode-2 tokens on disk are validated against `app_id` and
    /// refresh `last_used_at`.
    ///
    /// `servable` reports whether the compositor can still capture the stored
    /// source. Any failure — unknown token, wrong application, unservable
    /// selection — returns `None`, which the caller treats as "no usable
    /// restore data" per the contract.
    pub(crate) fn validate(
        &mut self,
        token: &str,
        app_id: &str,
        owner: Option<&str>,
        servable: &dyn Fn(&StoredSource) -> bool,
    ) -> Option<(u32, StoredSelection)> {
        if let Some(owner) = owner
            && let Some(entries) = self.memory.get_mut(owner)
        {
            for entry in entries.iter_mut() {
                if entry.token == token {
                    if entry.selection.app_id == app_id && servable(&entry.selection.source) {
                        entry.last_used_at = unix_now_secs();
                        return Some((PERSIST_MODE_APPLICATION, entry.selection.clone()));
                    }
                    return None;
                }
            }
        }
        let mut matched = None;
        for entry in &mut self.disk {
            if entry.token == token {
                if entry.selection.app_id == app_id && servable(&entry.selection.source) {
                    entry.last_used_at = unix_now_secs();
                    matched = Some(entry.selection.clone());
                }
                break;
            }
        }
        if let Some(selection) = matched {
            if let Err(error) = self.write_disk() {
                log::warn!("portal: could not update restore store timestamp: {error}");
            }
            return Some((PERSIST_MODE_REVOKABLE, selection));
        }
        None
    }

    /// Drop every mode-1 (in-memory) token of a vanished D-Bus unique name.
    pub(crate) fn drop_owner(&mut self, owner: &str) {
        self.memory.remove(owner);
    }

    /// Lazily prune disk tokens whose selections can no longer be served,
    /// writing the store back only when something was removed.
    pub(crate) fn prune(&mut self, servable: &dyn Fn(&StoredSource) -> bool) {
        let before = self.disk.len();
        self.disk.retain(|entry| servable(&entry.selection.source));
        if self.disk.len() != before
            && let Err(error) = self.write_disk()
        {
            log::warn!("portal: could not rewrite the pruned restore store: {error}");
        }
    }

    /// Return metadata for every persisted (mode-2) grant.
    pub(crate) fn list_disk(&self) -> Vec<PersistedGrantRecord> {
        self.disk
            .iter()
            .map(|entry| PersistedGrantRecord {
                grant_id: entry.grant_id.clone(),
                token: entry.token.clone(),
                app_id: entry.selection.app_id.clone(),
                source_type: entry.selection.source.kind_name(),
                target_label: entry.selection.source.target_label(),
                created_at: entry.created_at,
                last_used_at: entry.last_used_at,
            })
            .collect()
    }

    /// Revoke one persisted (mode-2) grant by its public `grant_id`.
    /// Returns the revoked secret `token` (for immediate termination of any
    /// live sessions backed by it) if found.
    pub(crate) fn revoke(&mut self, grant_id: &str) -> Option<String> {
        let index = self
            .disk
            .iter()
            .position(|entry| entry.grant_id == grant_id)?;
        let removed = self.disk.remove(index);
        if let Err(error) = self.write_disk() {
            log::warn!("portal: could not persist screencast revocation: {error}");
        }
        Some(removed.token)
    }

    /// Revoke every persisted (mode-2) grant. Returns all revoked secret
    /// tokens so live sessions backed by them can be terminated immediately.
    pub(crate) fn revoke_all(&mut self) -> Vec<String> {
        if self.disk.is_empty() {
            return Vec::new();
        }
        let tokens: Vec<String> = self.disk.drain(..).map(|entry| entry.token).collect();
        if let Err(error) = self.write_disk() {
            log::warn!("portal: could not persist screencast revoke-all: {error}");
        }
        tokens
    }

    fn write_disk(&self) -> io::Result<PathBuf> {
        let Some(dir) = self.data_dir.as_ref() else {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "no XDG data directory for the restore store",
            ));
        };
        let store = DiskStore {
            version: STORE_VERSION,
            tokens: self.disk.clone(),
        };
        let bytes = serde_json::to_vec(&store)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error.to_string()))?;
        crate::atomic::write_atomic(dir, STORE_FILE, &bytes)
    }
}

/// The restore store's data directory: `$XDG_DATA_HOME/atrium-portal`, with
/// the freedesktop fallback `~/.local/share/atrium-portal`.
pub(crate) fn data_dir() -> Option<PathBuf> {
    dirs::data_dir().map(|dir| dir.join("atrium-portal"))
}

/// Read and parse the store file; any failure is an empty store.
fn read_store(path: &Path) -> Option<Vec<StoredEntry>> {
    let dir = path.parent()?;
    let name = path.file_name()?.to_str()?;
    // Same `O_NOFOLLOW` discipline the writer uses: the store grants capture
    // consent, so a symlink substituted by another process of this user must
    // not be followed.
    let bytes = match crate::atomic::read_atomic(dir, name, MAX_STORE_BYTES) {
        Ok(Some(bytes)) => bytes,
        Ok(None) => {
            log::debug!(
                "portal: no usable screencast restore store at {}",
                path.display()
            );
            return None;
        }
        Err(error) => {
            log::warn!(
                "portal: could not read the screencast restore store {}: {error}",
                path.display()
            );
            return None;
        }
    };
    let store: DiskStore = serde_json::from_slice(&bytes)
        .map_err(|error| {
            log::warn!("portal: ignoring a corrupt screencast restore store: {error}");
            error
        })
        .ok()?;
    if store.version != STORE_VERSION {
        log::warn!(
            "portal: ignoring a restore store with unsupported version {}",
            store.version
        );
        return None;
    }
    Some(store.tokens)
}

fn unix_now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// A fresh 128-bit random value as lowercase hex.
fn random_hex_128() -> String {
    let mut bytes = [0_u8; 16];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write as _;
        let _ = write!(out, "{byte:02x}");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture_dir(tag: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "atrium-portal-restore-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ))
    }

    fn selection(app_id: &str) -> StoredSelection {
        StoredSelection {
            app_id: app_id.to_string(),
            source: StoredSource::Desktop,
            cursor_mode: 1,
        }
    }

    fn always(_: &StoredSource) -> bool {
        true
    }

    #[test]
    fn mode_2_tokens_validate_and_survive_a_reload() {
        let dir = fixture_dir("roundtrip");
        let mut store = RestoreStore::load(Some(dir.clone()));
        let token = store
            .issue(
                PERSIST_MODE_REVOKABLE,
                ":1.42",
                selection("org.example.App"),
            )
            .expect("mode-2 token");
        assert_eq!(token.len(), 32);
        let (mode, restored) = store
            .validate(&token, "org.example.App", None, &always)
            .expect("token validates");
        assert_eq!(mode, PERSIST_MODE_REVOKABLE);
        assert_eq!(restored, selection("org.example.App"));

        // The file is private and reloadable.
        use std::os::unix::fs::PermissionsExt;
        let file = dir.join(STORE_FILE);
        assert_eq!(
            std::fs::metadata(&file).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let mut reloaded = RestoreStore::load(Some(dir.clone()));
        assert_eq!(
            reloaded.validate(&token, "org.example.App", None, &always),
            Some((PERSIST_MODE_REVOKABLE, selection("org.example.App")))
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn validation_rejects_the_wrong_application_and_unknown_tokens() {
        let dir = fixture_dir("wrong-app");
        let mut store = RestoreStore::load(Some(dir.clone()));
        let token = store
            .issue(
                PERSIST_MODE_REVOKABLE,
                ":1.42",
                selection("org.example.App"),
            )
            .unwrap();
        assert!(
            store
                .validate(&token, "org.example.Other", None, &always)
                .is_none()
        );
        assert!(
            store
                .validate(
                    "00000000000000000000000000000000",
                    "org.example.App",
                    None,
                    &always
                )
                .is_none()
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn mode_1_tokens_live_in_memory_and_vanish_with_owner() {
        let mut store = RestoreStore::load(None);
        let token = store
            .issue(
                PERSIST_MODE_APPLICATION,
                ":1.42",
                selection("org.example.App"),
            )
            .expect("mode-1 token");
        assert_eq!(
            store.validate(&token, "org.example.App", Some(":1.42"), &always),
            Some((PERSIST_MODE_APPLICATION, selection("org.example.App")))
        );
        // Another connection of the same app never sees the token.
        assert!(
            store
                .validate(&token, "org.example.App", Some(":1.99"), &always)
                .is_none()
        );
        assert!(
            store
                .validate(&token, "org.example.App", None, &always)
                .is_none()
        );
        store.drop_owner(":1.42");
        assert!(
            store
                .validate(&token, "org.example.App", Some(":1.42"), &always)
                .is_none()
        );
        assert!(
            store
                .issue(PERSIST_MODE_APPLICATION, "", selection("org.example.App"))
                .is_none()
        );
    }

    #[test]
    fn window_sources_are_allowed_in_mode_1_and_rejected_in_mode_2() {
        let dir = fixture_dir("window-tier");
        let mut store = RestoreStore::load(Some(dir.clone()));
        let window_sel = StoredSelection {
            app_id: "com.obsproject.Studio".into(),
            source: StoredSource::Window { window: 42 },
            cursor_mode: 2,
        };
        assert!(
            store
                .issue(PERSIST_MODE_REVOKABLE, ":1.42", window_sel.clone())
                .is_none(),
            "Window must never be persisted on disk"
        );
        let mem_token = store
            .issue(PERSIST_MODE_APPLICATION, ":1.42", window_sel.clone())
            .expect("Window allowed in mode-1 memory store");
        assert_eq!(
            store.validate(&mem_token, "com.obsproject.Studio", Some(":1.42"), &always),
            Some((PERSIST_MODE_APPLICATION, window_sel))
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn workspace_and_revocation_roundtrip_without_leaking_tokens() {
        let dir = fixture_dir("workspace-revoke");
        let mut store = RestoreStore::load(Some(dir.clone()));
        let ws = StoredSelection {
            app_id: "com.obsproject.Studio".into(),
            source: StoredSource::Workspace {
                connector: "DP-1".into(),
                label: Some("Stream".into()),
                index: 1,
            },
            cursor_mode: 2,
        };
        let token = store
            .issue(PERSIST_MODE_REVOKABLE, ":1.42", ws.clone())
            .expect("workspace disk token");
        let grants = store.list_disk();
        assert_eq!(grants.len(), 1);
        assert_ne!(
            grants[0].grant_id, token,
            "grant_id must be distinct from the secret restore_token"
        );
        assert_eq!(grants[0].source_type, "workspace");
        assert_eq!(grants[0].target_label, "DP-1 · Stream");

        let revoked_token = store.revoke(&grants[0].grant_id).expect("grant revoked");
        assert_eq!(revoked_token, token);
        assert!(store.list_disk().is_empty());

        let mut reloaded = RestoreStore::load(Some(dir.clone()));
        assert!(
            reloaded
                .validate(&token, "com.obsproject.Studio", None, &always)
                .is_none()
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_corrupt_or_v1_store_fails_closed_and_is_replaced() {
        let dir = fixture_dir("corrupt");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(STORE_FILE), br#"{"version":1,"tokens":[]}"#).unwrap();
        let mut store = RestoreStore::load(Some(dir.clone()));
        assert!(store.list_disk().is_empty());

        let token = store
            .issue(
                PERSIST_MODE_REVOKABLE,
                ":1.42",
                selection("org.example.App"),
            )
            .unwrap();
        let mut reloaded = RestoreStore::load(Some(dir.clone()));
        assert!(
            reloaded
                .validate(&token, "org.example.App", None, &always)
                .is_some()
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn unservable_selections_do_not_restore_and_are_pruned() {
        let dir = fixture_dir("prune");
        let mut store = RestoreStore::load(Some(dir.clone()));
        let connector = StoredSelection {
            app_id: "org.example.App".into(),
            source: StoredSource::Output {
                connector: "HDMI-A-1".into(),
            },
            cursor_mode: 1,
        };
        let token = store
            .issue(PERSIST_MODE_REVOKABLE, ":1.42", connector)
            .unwrap();
        let nothing_servable = |_: &StoredSource| false;
        assert!(
            store
                .validate(&token, "org.example.App", None, &nothing_servable)
                .is_none()
        );
        store.prune(&nothing_servable);
        assert!(
            store
                .validate(&token, "org.example.App", None, &always)
                .is_none(),
            "a pruned token stays invalid even when it becomes servable again"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }
}

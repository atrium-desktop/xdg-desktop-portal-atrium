//! `org.atrium.Portal.ScreenCastPermissions`: user-session management
//! interface for auditing and revoking persisted ScreenCast restore grants
//! (ADR-0328).
//!
//! Exposed at `/org/atrium/Portal/ScreenCastPermissions` on the portal
//! backend's bus name (`org.freedesktop.impl.portal.desktop.atrium`).
//!
//! Security invariants:
//! - `[INV-PERSIST-04]` `List` returns public `grant_id` metadata only and
//!   never exposes raw `restore_token` secrets.
//! - `[INV-PERSIST-05]` `Revoke` and `RevokeAll` delete the persisted token(s)
//!   atomically and immediately enqueue `CastJob::CloseSession` for every live
//!   ScreenCast session backed by those tokens.
//!
//! ## Admission boundary
//!
//! Unlike the `org.freedesktop.impl.portal.*` backend interfaces, this
//! management interface is deliberately exempt from `CallerGuard` frontend-only
//! admission so same-user session settings tools can audit and revoke persisted
//! grants directly on the user's session bus. No secret material is ever
//! returned by any method here.

use std::sync::{Arc, Mutex, mpsc};

use atrium_portal_request::sync;

use super::{CastJob, RestoreStore, SessionRegistry};

/// Object path where [`ScreenCastPermissionsIface`] is exported.
pub(crate) const PERMISSIONS_PATH: &str = "/org/atrium/Portal/ScreenCastPermissions";

/// Wire record returned by `List`:
/// `(grant_id, app_id, source_type, target_label, created_at, last_used_at, active_sessions)`.
pub(crate) type PermissionEntry = (String, String, String, String, u64, u64, u32);

pub(crate) struct ScreenCastPermissionsIface {
    pub(crate) sessions: Arc<Mutex<SessionRegistry>>,
    pub(crate) restore_store: Arc<Mutex<RestoreStore>>,
    pub(crate) jobs: mpsc::SyncSender<CastJob>,
}

#[zbus::interface(name = "org.atrium.Portal.ScreenCastPermissions")]
impl ScreenCastPermissionsIface {
    /// List every persisted (mode-2) ScreenCast grant with its active session
    /// count. Never returns raw `restore_token` secrets.
    fn list(&self) -> Vec<PermissionEntry> {
        let grants = sync::lock(&self.restore_store, "screencast restore store").list_disk();
        let sessions = sync::lock(&self.sessions, "screencast sessions");
        grants
            .into_iter()
            .map(|grant| {
                let active = sessions.active_count_for_token(&grant.token);
                (
                    grant.grant_id,
                    grant.app_id,
                    grant.source_type.to_string(),
                    grant.target_label,
                    grant.created_at,
                    grant.last_used_at,
                    active,
                )
            })
            .collect()
    }

    /// Revoke one persisted ScreenCast grant by `grant_id` and immediately
    /// close any live ScreenCast sessions backed by it.
    fn revoke(&self, grant_id: &str) -> bool {
        let revoked = sync::lock(&self.restore_store, "screencast restore store").revoke(grant_id);
        let Some(token) = revoked else {
            return false;
        };
        let paths = sync::lock(&self.sessions, "screencast sessions").paths_for_tokens(&[token]);
        for session_path in paths {
            if let Err(error) = self.jobs.try_send(CastJob::CloseSession {
                session_path: session_path.clone(),
            }) {
                log::error!(
                    "portal: could not enqueue CloseSession for revoked grant '{grant_id}' \
                     on session {session_path}: {error}"
                );
            }
        }
        true
    }

    /// Revoke every persisted ScreenCast grant and immediately close all live
    /// ScreenCast sessions backed by them. Returns the number of grants
    /// revoked.
    fn revoke_all(&self) -> u32 {
        let tokens = sync::lock(&self.restore_store, "screencast restore store").revoke_all();
        let count = tokens.len() as u32;
        if !tokens.is_empty() {
            let paths = sync::lock(&self.sessions, "screencast sessions").paths_for_tokens(&tokens);
            for session_path in paths {
                if let Err(error) = self.jobs.try_send(CastJob::CloseSession {
                    session_path: session_path.clone(),
                }) {
                    log::error!(
                        "portal: could not enqueue CloseSession during RevokeAll \
                         on session {session_path}: {error}"
                    );
                }
            }
        }
        count
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::screencast::restore::{PERSIST_MODE_REVOKABLE, StoredSelection, StoredSource};
    use crate::screencast::session::CastSource;

    #[test]
    fn list_omits_tokens_and_revoke_closes_matching_sessions() {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = Arc::new(Mutex::new(RestoreStore::load(Some(
            dir.path().to_path_buf(),
        ))));
        let token = store
            .lock()
            .unwrap()
            .issue(
                PERSIST_MODE_REVOKABLE,
                ":1.42",
                StoredSelection {
                    app_id: "com.obsproject.Studio".into(),
                    source: StoredSource::Output {
                        connector: "DP-1".into(),
                    },
                    cursor_mode: 2,
                },
            )
            .expect("mode-2 grant");

        let sessions = Arc::new(Mutex::new(SessionRegistry::default()));
        {
            let mut reg = sessions.lock().unwrap();
            reg.insert("/session/1", "com.obsproject.Studio", Some(":1.42".into()))
                .unwrap();
            reg.mark_sources_selected(
                "/session/1",
                "com.obsproject.Studio",
                CastSource::Monitor {
                    output: Some("DP-1".into()),
                },
                2,
                PERSIST_MODE_REVOKABLE,
                Some((PERSIST_MODE_REVOKABLE, token.clone())),
            )
            .unwrap();
            let _ = reg
                .reserve_start("/session/1", "com.obsproject.Studio")
                .unwrap();
        }

        let (tx, rx) = mpsc::sync_channel(8);
        let iface = ScreenCastPermissionsIface {
            sessions: Arc::clone(&sessions),
            restore_store: Arc::clone(&store),
            jobs: tx,
        };

        let listed = iface.list();
        assert_eq!(listed.len(), 1);
        let (grant_id, app_id, source_type, target_label, _, _, active) = &listed[0];
        assert_ne!(grant_id, &token);
        assert_eq!(app_id, "com.obsproject.Studio");
        assert_eq!(source_type, "output");
        assert_eq!(target_label, "DP-1");
        assert_eq!(*active, 1);

        assert!(iface.revoke(grant_id));
        assert!(iface.list().is_empty());
        assert!(!iface.revoke(grant_id));

        match rx.try_recv() {
            Ok(CastJob::CloseSession { session_path }) => assert_eq!(session_path, "/session/1"),
            Ok(_) => panic!("expected CloseSession for revoked grant"),
            Err(error) => panic!("expected CloseSession for revoked grant, got {error}"),
        }
    }
}

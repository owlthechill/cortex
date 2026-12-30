//! Smarter notifications: stable ids and tap→route bookkeeping.
//!
//! Every OS notification Cortex shows gets a deterministic numeric id plus a
//! stored "route" describing where a tap should land inside the app (a subject,
//! a calendar day). The frontend listens for the notification plugin's
//! `actionPerformed` event, resolves the id via the `notification_route`
//! command, and navigates — deep links that work without APNs or any server.

use crate::db::AppState;
use crate::error::Result;
use crate::repo;
use serde_json::{json, Value};
use tauri::{AppHandle, Manager};

/// Settings key holding the id→route list. Deliberately NOT in the sync
/// allowlist: notification ids are per-device state.
const K_ROUTES: &str = "notif_routes";
/// Keep the route list bounded; oldest entries fall off first.
const ROUTES_CAP: usize = 300;

/// Deterministic positive i32 for a notification key (FNV-1a folded to 31 bits).
/// Stable ids let a tap after an app restart still resolve.
pub fn notif_id(key: &str) -> i32 {
    let mut h: u32 = 0x811c_9dc5;
    for b in key.as_bytes() {
        h ^= u32::from(*b);
        h = h.wrapping_mul(0x0100_0193);
    }
    (h & 0x7fff_ffff) as i32
}

/// Routes are stored as a JSON array (order = insertion age) of objects that
/// carry an `id` field plus the route payload itself.
fn load_routes(c: &rusqlite::Connection) -> Vec<Value> {
    repo::get_setting(c, K_ROUTES)
        .ok()
        .flatten()
        .and_then(|s| serde_json::from_str::<Vec<Value>>(&s).ok())
        .unwrap_or_default()
}

/// Remember where tapping notification `id` should take the user.
pub fn set_route(app: &AppHandle, id: i32, mut route: Value) {
    let state = app.state::<AppState>();
    let Ok(c) = state.db.lock() else { return };
    if let Some(obj) = route.as_object_mut() {
        obj.insert("id".into(), json!(id));
    }
    let mut routes = load_routes(&c);
    routes.retain(|r| r.get("id").and_then(Value::as_i64) != Some(i64::from(id)));
    routes.push(route);
    if routes.len() > ROUTES_CAP {
        let drop = routes.len() - ROUTES_CAP;
        routes.drain(..drop);
    }
    let _ = repo::set_setting(&c, K_ROUTES, &Value::Array(routes).to_string());
}

/// Resolve a tapped notification id back to its route (frontend navigation).
#[tauri::command]
pub fn notification_route(state: tauri::State<AppState>, id: i32) -> Result<Option<Value>> {
    let c = state.db.lock().unwrap();
    Ok(load_routes(&c)
        .into_iter()
        .find(|r| r.get("id").and_then(Value::as_i64) == Some(i64::from(id))))
}

/// Show a notification (best-effort) with a stable id and a tap route.
pub fn notify_routed(app: &AppHandle, key: &str, title: &str, body: &str, route: Value) {
    use tauri_plugin_notification::NotificationExt;
    let id = notif_id(key);
    set_route(app, id, route);
    let _ = app
        .notification()
        .builder()
        .id(id)
        .title(title)
        .body(body)
        .show();
}

#[cfg(test)]
mod tests {
    use super::notif_id;

    #[test]
    fn notif_ids_are_stable_positive_and_distinct() {
        assert_eq!(notif_id("ev:assign:1:d"), notif_id("ev:assign:1:d"));
        assert!(notif_id("ev:assign:1:d") > 0);
        assert!(notif_id("src:abc") > 0);
        assert_ne!(notif_id("ev:assign:1:d"), notif_id("ev:assign:1:h"));
        assert_ne!(notif_id("src:abc"), notif_id("ev:abc"));
    }
}

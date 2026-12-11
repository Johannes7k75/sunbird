//! The screen or window Toggle Screen Share shares without asking, kept as
//! the desktop portal's restore token in `go-live-pick.json` in Sunbird's
//! home.
//!
//! A plugin's pick opens the portal from a child of Discord, so the portal
//! files the token under Discord's own app id, and Discord's keybind sessions
//! may restore it ([`crate::go_live_keybind`] sends it). A token restores once
//! and the portal answers with the next one, which replaces it here: that is
//! still the same pick. Every token stays out of logs.

use std::{
   fs,
   io::Write as _,
   os::unix::fs::OpenOptionsExt as _,
   path::PathBuf,
   process::{
      Command,
      Stdio,
   },
   sync::atomic::{
      AtomicBool,
      Ordering,
   },
};

use phoenix_runtime::ScreenSource;
use serde::{
   Deserialize,
   Serialize,
};

const FILE: &str = "go-live-pick.json";

/// Asks the portal for one screen or window, kept until revoked, and prints
/// `picked <source type>` and the restore token on two lines, or
/// `cancelled`. Closes the session right after `Start`, which only mints the
/// token.
const PICK_PY: &str = r#"
import sys
import gi
gi.require_version("Gio", "2.0")
from gi.repository import Gio, GLib

DEST = "org.freedesktop.portal.Desktop"
PATH = "/org/freedesktop/portal/desktop"
CAST = "org.freedesktop.portal.ScreenCast"

bus = Gio.bus_get_sync(Gio.BusType.SESSION, None)
sender = bus.get_unique_name()[1:].replace(".", "_")
loop = GLib.MainLoop()
serial = [0]

def request(method, signature, args, options):
    serial[0] += 1
    token = "sunbird%d" % serial[0]
    options["handle_token"] = GLib.Variant("s", token)
    path = "/org/freedesktop/portal/desktop/request/%s/%s" % (sender, token)
    reply = {}
    def response(_bus, _sender, _path, _iface, _signal, params):
        reply["code"], reply["results"] = params.unpack()
        loop.quit()
    sub = bus.signal_subscribe(DEST, "org.freedesktop.portal.Request", "Response", path,
                               None, Gio.DBusSignalFlags.NONE, response)
    bus.call_sync(DEST, PATH, CAST, method, GLib.Variant(signature, (*args, options)),
                  None, Gio.DBusCallFlags.NONE, -1, None)
    loop.run()
    bus.signal_unsubscribe(sub)
    return reply["code"], reply["results"]

available = bus.call_sync(DEST, PATH, "org.freedesktop.DBus.Properties", "Get",
                          GLib.Variant("(ss)", (CAST, "AvailableSourceTypes")),
                          None, Gio.DBusCallFlags.NONE, -1, None).unpack()[0]
code, results = request("CreateSession", "(a{sv})", (),
                        {"session_handle_token": GLib.Variant("s", "sunbird")})
if code != 0:
    sys.exit("CreateSession answered %d" % code)
session = results["session_handle"]
try:
    code, _ = request("SelectSources", "(oa{sv})", (session,), {
        "types": GLib.Variant("u", (available & 3) or 1),
        "multiple": GLib.Variant("b", False),
        "persist_mode": GLib.Variant("u", 2),
    })
    if code == 0:
        code, results = request("Start", "(osa{sv})", (session, ""), {})
    if code == 1:
        print("cancelled")
    elif code != 0:
        sys.exit("the portal answered %d" % code)
    elif not results.get("restore_token"):
        sys.exit("the portal kept nothing to restore")
    else:
        streams = results.get("streams") or [(0, {})]
        print("picked %d" % streams[0][1].get("source_type", 1))
        print(results["restore_token"])
finally:
    bus.call_sync(DEST, session, "org.freedesktop.portal.Session", "Close", None, None,
                  Gio.DBusCallFlags.NONE, -1, None)
"#;

/// The portal's `source_type` for a window.
const WINDOW: u32 = 2;

#[derive(Serialize, Deserialize)]
struct Pick {
   token:  String,
   source: Source,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Source {
   Monitor,
   Window,
}

impl From<Source> for ScreenSource {
   fn from(source: Source) -> Self {
      match source {
         Source::Monitor => Self::Monitor,
         Source::Window => Self::Window,
      }
   }
}

static PICKING: AtomicBool = AtomicBool::new(false);

fn path() -> Option<PathBuf> {
   phoenix_runtime::state().map(|state| state.home.join(FILE))
}

fn load() -> Option<Pick> {
   serde_json::from_slice(&fs::read(path()?).ok()?).ok()
}

fn save(pick: &Pick) -> Result<(), String> {
   let path = path().ok_or("Sunbird has no home yet")?;
   let body = serde_json::to_vec(pick).map_err(|err| err.to_string())?;
   let staged = path.with_extension("json.new");
   let mut file = fs::OpenOptions::new()
      .write(true)
      .create(true)
      .truncate(true)
      .mode(0o600)
      .open(&staged)
      .map_err(|err| format!("{}: {err}", staged.display()))?;
   file
      .write_all(&body)
      .and_then(|()| file.sync_all())
      .and_then(|()| fs::rename(&staged, &path))
      .map_err(|err| format!("{}: {err}", path.display()))
}

/// Opens the portal's picker and keeps what is chosen. `None` when it was
/// cancelled, which keeps the earlier pick.
pub fn pick() -> Result<Option<ScreenSource>, String> {
   if PICKING.swap(true, Ordering::AcqRel) {
      return Err("The screen picker is already open".to_owned());
   }
   let picked = ask();
   PICKING.store(false, Ordering::Release);
   let Some(pick) = picked? else {
      return Ok(None);
   };
   save(&pick)?;
   Ok(Some(pick.source.into()))
}

fn ask() -> Result<Option<Pick>, String> {
   let output = Command::new("python3")
      .args(["-I", "-c", PICK_PY])
      .stdin(Stdio::null())
      .stdout(Stdio::piped())
      .stderr(Stdio::piped())
      .output()
      .map_err(|err| format!("python3 for the screen picker: {err}"))?;
   let stdout = String::from_utf8(output.stdout).map_err(|_| "the picker answered no text")?;
   let mut lines = stdout.lines();
   match lines.next().map(str::trim) {
      Some("cancelled") => Ok(None),
      Some(line) if line.starts_with("picked ") => {
         let source = match line["picked ".len()..].parse::<u32>() {
            Ok(WINDOW) => Source::Window,
            _ => Source::Monitor,
         };
         let token = lines
            .next()
            .map(str::trim)
            .filter(|token| !token.is_empty())
            .ok_or("the portal kept nothing to restore")?;
         Ok(Some(Pick {
            token: token.to_owned(),
            source,
         }))
      },
      _ => {
         let stderr = String::from_utf8_lossy(&output.stderr);
         let reason = stderr.lines().last().unwrap_or("no answer").trim();
         Err(format!(
            "The screen picker failed ({reason}). It needs python3 with GObject \
             introspection and xdg-desktop-portal"
         ))
      },
   }
}

pub fn chosen() -> Option<ScreenSource> {
   load().map(|pick| pick.source.into())
}

pub fn forget() {
   if let Some(path) = path()
      && let Err(err) = fs::remove_file(&path)
      && err.kind() != std::io::ErrorKind::NotFound
   {
      log::warn!("go live pick: {}: {err}", path.display());
   }
}

/// The token a keybind press sends, if a pick is kept.
pub fn token() -> Option<String> {
   load().map(|pick| pick.token)
}

/// Keeps `token`, the one the portal answered a restore with, for the kept
/// pick. A forgotten pick stays forgotten.
pub fn refresh(token: &str) {
   let Some(mut pick) = load() else {
      return;
   };
   token.clone_into(&mut pick.token);
   if let Err(err) = save(&pick) {
      log::warn!("go live pick: {err}");
   }
}

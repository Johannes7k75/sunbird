//! The in-game overlay over a chosen screen while no game runs, for the
//! `overlay-anywhere-<screen>` tweak ([`phoenix_sigs::locate::overlay`]).
//!
//! Linux Phoenix opens its overlay only for a tracked game's pid, and shows
//! it while the `KWin` script reports that game's window focused. While a
//! plugin holds the tweak, an idle stand-in process gives the overlay a pid
//! whenever Discord's target getter finds no game, the running game lookup
//! answers for that pid with an empty game, and each `KWin` report is
//! rewritten so the chosen screen, whole, is the game's window and any window
//! but the overlay's own counts as the game being focused. A detected game
//! takes the getter back from the stand-in, and its reports pass untouched.
//! With `overlay-over-games` held too, the overlay also stays up over that
//! game while a Discord window is focused.

use std::{
   collections::VecDeque,
   process::{
      Child,
      Command,
      Stdio,
   },
   sync::{
      Mutex,
      OnceLock,
      PoisonError,
      atomic::{
         AtomicBool,
         AtomicU8,
         AtomicU32,
         Ordering,
      },
      mpsc::{
         self,
         Sender,
      },
   },
};

use phoenix_hook::image::Image;
use phoenix_sigs::locate::overlay::{
   self,
   NO_GAME,
   Overlay,
   TAG,
};
use serde::{
   Deserialize,
   Serialize,
};

/// `fn(out: &mut Target, cx) -> &mut Target`.
type TargetFn = unsafe extern "C" fn(*mut u8, *mut u8) -> *mut u8;
/// `fn() -> u8`.
type ModeFn = unsafe extern "C" fn() -> u8;
/// `fn(pid, requested, 0, enabled, cx) -> (method, empty)` in `al` and `dl`.
type ResolveFn = unsafe extern "C" fn(u32, u8, u8, u8, *mut u8) -> Pair;
/// `serde_json::from_str::<Report>(out, ptr, len) -> out`.
type ReportFn = unsafe extern "C" fn(*mut u8, *const u8, usize) -> *mut u8;
/// `fn(out: &mut Option<RunningGame>, games, pid) -> out`.
type LookupFn = unsafe extern "C" fn(*mut u8, *mut u8, u32) -> *mut u8;

/// `fn(cx) -> Option<&Windows>`, Discord's own windows.
type WindowsFn = unsafe extern "C" fn(*mut u8) -> *const u8;

/// A two-word return, `rax` then `rdx`.
#[repr(C)]
struct Pair {
   rax: u64,
   rdx: u64,
}

/// `Target`'s size, from the getter's stores.
const TARGET_SIZE: usize = 12;
/// `RunningGame`'s size, and where its fields sit, from its clone and drop.
const GAME_SIZE: usize = 0x108;
/// An enum whose variant 2 holds no string.
const GAME_SOURCE: usize = 0x20;
/// Three `String`s.
const GAME_STRINGS: [usize; 3] = [0x48, 0x60, 0x78];
/// A `Vec<u32>`.
const GAME_IDS: usize = 0x90;
/// Two optional strings, `None` as a capacity of `u64::MAX`.
const GAME_OPTIONAL: [usize; 2] = [0xA8, 0xC0];
/// A `BTreeMap`, empty with a null root.
const GAME_MAP: usize = 0xE0;
const GAME_PID: usize = 0xF8;
/// `Option<RunningGame>`'s `None`, in its first word.
const NO_RUNNING_GAME: u64 = 2;

/// Rewritten reports kept alive, in case the parsed `Report` borrows from its
/// input for as long as the D-Bus handler holds the original.
const KEPT: usize = 16;

/// The originals, each set as soon as its hook is in, so a detour always has
/// one to call even when a later hook fails.
static TARGET: OnceLock<TargetFn> = OnceLock::new();
static REPORT: OnceLock<ReportFn> = OnceLock::new();
static LOOKUP: OnceLock<LookupFn> = OnceLock::new();
static WINDOWS: OnceLock<WindowsFn> = OnceLock::new();
static CALLEES: OnceLock<(ModeFn, ResolveFn)> = OnceLock::new();
/// Whether every hook went in. Holds are refused otherwise, so [`PID`] stays 0
/// and the detours pass through.
static READY: AtomicBool = AtomicBool::new(false);
/// The stand-in's pid, 0 while no plugin holds the tweak.
static PID: AtomicU32 = AtomicU32::new(0);
/// The screen held, counted from 1, 0 for none.
static SCREEN: AtomicU8 = AtomicU8::new(0);
/// Whether the getter last answered with the stand-in.
static STANDING_IN: AtomicBool = AtomicBool::new(false);
/// Whether the overlay stays up over a detected game too while Discord is
/// focused.
static OVER_GAMES: AtomicBool = AtomicBool::new(false);
/// Ends the stand-in when dropped: its keeper thread waits on the other end.
static KEEPER: Mutex<Option<Sender<()>>> = Mutex::new(None);
static GEOMETRY: Mutex<Option<Screen>> = Mutex::new(None);
static REWRITTEN: Mutex<VecDeque<String>> = Mutex::new(VecDeque::new());

/// Hooks the target getter, the report parser, the running game lookup and
/// the visibility gate's window fetch from [`crate::prepare`], before
/// Discord's threads run.
pub fn install(image: &Image<'static>, ix: &crate::located::LazyIndex<'_>) {
   let found: Overlay = match crate::located::get("overlay::overlay", || overlay::overlay(ix)) {
      Ok(found) => found,
      Err(err) => {
         log::warn!("overlay anywhere: {err}, the overlay keeps to games");
         return;
      },
   };
   // SAFETY: the locator found `mode` and `resolve` as the getter's own
   // callees with these signatures.
   let callees = unsafe {
      (
         std::mem::transmute::<usize, ModeFn>(found.mode),
         std::mem::transmute::<usize, ResolveFn>(found.resolve),
      )
   };
   let _ = CALLEES.set(callees);
   let mut hooked = 0;
   for &site in &found.sites {
      // SAFETY: runs before Discord's threads, and the detour has the
      // getter's ABI.
      let original = unsafe {
         crate::hook_call::<TargetFn>(
            image,
            site,
            target_detour as *const () as usize,
            "overlay target getter",
         )
      };
      if let Some(original) = original {
         let _ = TARGET.set(original);
         hooked += 1;
      }
   }
   if hooked != found.sites.len() {
      return;
   }
   // SAFETY: runs before Discord's threads, and the detour has the parser's
   // ABI.
   match unsafe { image.hook_entry(found.report, report_detour as *const () as usize) } {
      // SAFETY: the trampoline replays the displaced instructions and
      // continues in the parser.
      Ok(trampoline) => {
         let _ = REPORT.set(unsafe { std::mem::transmute::<usize, ReportFn>(trampoline) });
      },
      Err(err) => {
         log::warn!("overlay anywhere: report parser: {err}");
         return;
      },
   }
   // SAFETY: an aligned pointer slot in the image, swapped from `prepare`
   // before Discord's threads; the detour has the lookup's ABI.
   match unsafe { image.swap_words(&[(found.lookup, lookup_detour as *const () as usize)]) } {
      // SAFETY: the slot held the lookup's address.
      Ok(old) if let Some(&old) = old.first() => {
         let _ = LOOKUP.set(unsafe { std::mem::transmute::<usize, LookupFn>(old) });
      },
      Ok(_) => return,
      Err(err) => {
         log::warn!("overlay anywhere: running game lookup: {err}");
         return;
      },
   }
   // SAFETY: runs before Discord's threads, and the detour has the window
   // fetch's ABI.
   let windows = unsafe {
      crate::hook_call::<WindowsFn>(
         image,
         found.focus,
         windows_detour as *const () as usize,
         "overlay focused window fetch",
      )
   };
   let Some(windows) = windows else {
      return;
   };
   let _ = WINDOWS.set(windows);
   READY.store(true, Ordering::Release);
   log::info!(
      "overlay anywhere: hooked {} calls to {:#x} and the report parser @ {:#x}",
      found.sites.len(),
      found.target,
      found.report
   );
}

/// Whether this build's overlay was hooked.
pub fn ready() -> bool {
   READY.load(Ordering::Acquire)
}

/// Keeps the overlay up over a detected game while Discord is focused.
pub fn over_games(on: bool) {
   if OVER_GAMES.swap(on, Ordering::AcqRel) != on {
      log::info!("overlay anywhere: over games while Discord is focused {}", if on { "on" } else { "off" });
   }
}

/// Opens the overlay over `screen` (counted from 1, in KDE's priority order)
/// while no game runs, or stops with `None`.
pub fn set(screen: Option<u8>) {
   let screen = screen.unwrap_or(0);
   if SCREEN.swap(screen, Ordering::AcqRel) == screen {
      return;
   }
   if screen == 0 {
      PID.store(0, Ordering::Release);
      *GEOMETRY.lock().unwrap_or_else(PoisonError::into_inner) = None;
      let keeper = KEEPER.lock().unwrap_or_else(PoisonError::into_inner).take();
      drop(keeper);
      log::info!("overlay anywhere: off");
      return;
   }
   // kscreen-doctor takes a moment, and holds are applied under a lock.
   let spawned = std::thread::Builder::new()
      .name("overlay-anywhere".to_owned())
      .spawn(move || start(screen));
   if let Err(err) = spawned {
      log::warn!("overlay anywhere: {err}");
   }
}

fn start(screen: u8) {
   let geometry = match screens().map(|all| pick(all, screen)) {
      Ok(Some(geometry)) => geometry,
      Ok(None) => {
         log::warn!("overlay anywhere: KDE lists no enabled screen");
         return;
      },
      Err(err) => {
         log::warn!("overlay anywhere: {err}");
         return;
      },
   };
   if SCREEN.load(Ordering::Acquire) != screen {
      return;
   }
   log::info!(
      "overlay anywhere: screen {screen} is {} ({}x{} at scale {})",
      geometry.output,
      geometry.width,
      geometry.height,
      geometry.scale
   );
   *GEOMETRY.lock().unwrap_or_else(PoisonError::into_inner) = Some(geometry);
   let mut keeper = KEEPER.lock().unwrap_or_else(PoisonError::into_inner);
   if keeper.is_some() {
      return;
   }
   let mut child = match spawn_stand_in() {
      Ok(child) => child,
      Err(err) => {
         log::warn!("overlay anywhere: no stand-in: {err}");
         return;
      },
   };
   let (stop, stopped) = mpsc::channel::<()>();
   *keeper = Some(stop);
   drop(keeper);
   let pid = child.id();
   PID.store(pid, Ordering::Release);
   log::info!("overlay anywhere: stand-in pid {pid}");
   // This thread stays until the hold goes: the child's death signal follows
   // the thread that spawned it, and reaping it here keeps its pid from being
   // handed to another process while Discord may still ask for it.
   let _ = stopped.recv();
   let _ = PID.compare_exchange(pid, 0, Ordering::AcqRel, Ordering::Acquire);
   let _ = child.kill();
   let _ = child.wait();
}

/// An idle process for the overlay to be opened for, ended with the thread
/// that spawns it.
fn spawn_stand_in() -> std::io::Result<Child> {
   let mut command = Command::new("sleep");
   command
      .arg("infinity")
      .env_remove("LD_PRELOAD")
      .stdin(Stdio::null())
      .stdout(Stdio::null())
      .stderr(Stdio::null());
   let die_with_parent = || {
      // SAFETY: PR_SET_PDEATHSIG takes a signal number and nothing else.
      if unsafe { libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM) } == -1 {
         return Err(std::io::Error::last_os_error());
      }
      Ok(())
   };
   // SAFETY: the hook only calls `prctl`, which is async-signal-safe and
   // touches only the child.
   unsafe {
      std::os::unix::process::CommandExt::pre_exec(&mut command, die_with_parent);
   }
   command.spawn()
}

/// A screen in `KWin`'s logical pixels, as the `KWin` script reports a window.
#[derive(Clone, Debug, PartialEq)]
struct Screen {
   output: String,
   width:  i64,
   height: i64,
   scale:  f64,
}

#[derive(Deserialize)]
struct Doctor {
   outputs: Vec<DoctorOutput>,
}

#[derive(Deserialize)]
struct DoctorOutput {
   name:     String,
   #[serde(default)]
   enabled:  bool,
   #[serde(default)]
   priority: u32,
   size:     Size,
   #[serde(default = "one")]
   scale:    f64,
   /// 1 none, 2 left, 4 inverted, 8 right.
   #[serde(default = "rotation_none")]
   rotation: u32,
}

#[derive(Deserialize)]
struct Size {
   width:  f64,
   height: f64,
}

const fn one() -> f64 {
   1.0
}

const fn rotation_none() -> u32 {
   1
}

/// KDE's enabled screens, from `kscreen-doctor -j`.
fn screens() -> Result<Vec<DoctorOutput>, String> {
   let output = Command::new("kscreen-doctor")
      .arg("-j")
      .env_remove("LD_PRELOAD")
      .stdin(Stdio::null())
      .stderr(Stdio::null())
      .output()
      .map_err(|err| format!("kscreen-doctor: {err}"))?;
   if !output.status.success() {
      return Err(format!("kscreen-doctor exited with {}", output.status));
   }
   let doctor: Doctor =
      serde_json::from_slice(&output.stdout).map_err(|err| format!("kscreen-doctor: {err}"))?;
   Ok(doctor.outputs)
}

/// The `screen`th enabled output by priority (1 is the primary), the last
/// when there are fewer.
fn pick(mut outputs: Vec<DoctorOutput>, screen: u8) -> Option<Screen> {
   outputs.retain(|output| output.enabled);
   // Priority 0 means unset, after every numbered one.
   outputs.sort_by_key(|output| (output.priority == 0, output.priority));
   let index = usize::from(screen.max(1) - 1).min(outputs.len().checked_sub(1)?);
   let output = outputs.into_iter().nth(index)?;
   let scale = if output.scale > 0.0 {
      output.scale
   } else {
      1.0
   };
   let (width, height) = if matches!(output.rotation, 2 | 8) {
      (output.size.height, output.size.width)
   } else {
      (output.size.width, output.size.height)
   };
   #[expect(
      clippy::cast_possible_truncation,
      reason = "screen sizes are far inside i64"
   )]
   Some(Screen {
      output: output.name,
      width: (width / scale).round() as i64,
      height: (height / scale).round() as i64,
      scale,
   })
}

/// The `KWin` script's report. Everything this does not change passes through.
#[derive(Deserialize, Serialize)]
struct Report {
   #[serde(default, skip_serializing_if = "Option::is_none")]
   active: Option<String>,
   #[serde(default, skip_serializing_if = "Option::is_none")]
   game:   Option<serde_json::Value>,
   #[serde(flatten)]
   rest:   serde_json::Map<String, serde_json::Value>,
}

#[derive(Serialize)]
struct GameWindow<'a> {
   minimized:  bool,
   fullscreen: bool,
   x:          i64,
   y:          i64,
   width:      i64,
   height:     i64,
   output:     &'a str,
   scale:      f64,
}

/// `report` with `screen` as the game's window, focused unless the overlay
/// itself is, so the overlay stays up over Discord's own window too. `None`
/// when it already names a game window.
fn rewrite(report: &str, screen: &Screen) -> Option<String> {
   let mut parsed: Report = serde_json::from_str(report).ok()?;
   if parsed.game.is_some() {
      return None;
   }
   if matches!(parsed.active.as_deref(), Some("other" | "none" | "discord")) {
      parsed.active = Some("game".to_owned());
   }
   parsed.game = serde_json::to_value(GameWindow {
      minimized:  false,
      fullscreen: true,
      x:          0,
      y:          0,
      width:      screen.width,
      height:     screen.height,
      output:     &screen.output,
      scale:      screen.scale,
   })
   .ok();
   serde_json::to_string(&parsed).ok()
}

unsafe extern "C" fn target_detour(out: *mut u8, cx: *mut u8) -> *mut u8 {
   let Some(original) = TARGET.get() else {
      return out;
   };
   // SAFETY: the same arguments Discord passed.
   let ret = unsafe { original(out, cx) };
   let pid = PID.load(Ordering::Acquire);
   // SAFETY: `out` is the getter's 12-byte `Target`, filled by the call.
   let target = unsafe { std::slice::from_raw_parts_mut(out, TARGET_SIZE) };
   let Some(&(mode, resolve)) = CALLEES.get().filter(|_| pid != 0) else {
      return ret;
   };
   if target[TAG.cast_unsigned()] != NO_GAME {
      if STANDING_IN.swap(false, Ordering::AcqRel) {
         let game = u32::from_le_bytes([target[0], target[1], target[2], target[3]]);
         log::info!("overlay anywhere: game pid {game} takes the overlay");
      }
      return ret;
   }
   // The getter's own choice: mode 1 asks for method 2, others for method 1.
   // SAFETY: `mode` takes nothing.
   let mode = unsafe { mode() };
   let requested = if mode == 1 { 2 } else { 1 };
   // SAFETY: the arguments the getter passes, with this call's `cx`.
   let resolved = unsafe { resolve(pid, requested, 0, 1, cx) };
   target[..4].copy_from_slice(&pid.to_le_bytes());
   target[4] = resolved.rax.to_le_bytes()[0];
   target[5] = 1;
   target[6] = 1;
   target[7] = 1;
   target[8] = 0;
   target[9] = mode;
   target[10] = 1;
   target[11] = resolved.rdx.to_le_bytes()[0] & 1;
   if !STANDING_IN.swap(true, Ordering::AcqRel) {
      log::info!(
         "overlay anywhere: standing in as pid {pid} (method {})",
         target[4]
      );
   }
   ret
}

/// The overlay's visibility gate fetches Discord's windows only to hide the
/// overlay while one is focused. While the stand-in holds it, or over a game
/// with [`over_games`] on, the gate sees none, so the overlay stays up over
/// Discord too.
unsafe extern "C" fn windows_detour(cx: *mut u8) -> *const u8 {
   if OVER_GAMES.load(Ordering::Acquire)
      || STANDING_IN.load(Ordering::Acquire) && PID.load(Ordering::Acquire) != 0
   {
      return std::ptr::null();
   }
   let Some(original) = WINDOWS.get() else {
      return std::ptr::null();
   };
   // SAFETY: the argument Discord passed.
   unsafe { original(cx) }
}

/// Answers the running game lookup for the stand-in with a game that owns no
/// heap memory, so Discord's clone and drop of it allocate and free nothing.
unsafe extern "C" fn lookup_detour(out: *mut u8, games: *mut u8, pid: u32) -> *mut u8 {
   let Some(original) = LOOKUP.get() else {
      return out;
   };
   // SAFETY: the same arguments Discord passed.
   let ret = unsafe { original(out, games, pid) };
   if pid == 0 || pid != PID.load(Ordering::Acquire) {
      return ret;
   }
   // SAFETY: `out` is an `Option<RunningGame>` of `GAME_SIZE` bytes the call
   // just wrote.
   let game = unsafe { std::slice::from_raw_parts_mut(out, GAME_SIZE) };
   if game[..8] != NO_RUNNING_GAME.to_le_bytes() {
      return ret;
   }
   game.fill(0);
   let mut word = |at: usize, value: u64| game[at..at + 8].copy_from_slice(&value.to_le_bytes());
   word(GAME_SOURCE, 2);
   // Empty vectors: no capacity and a dangling pointer at the item alignment.
   for at in GAME_STRINGS {
      word(at + 8, 1);
   }
   word(GAME_IDS + 8, 4);
   for at in GAME_OPTIONAL {
      word(at, u64::MAX);
   }
   word(GAME_MAP, 0);
   game[GAME_PID..GAME_PID + 4].copy_from_slice(&pid.to_le_bytes());
   ret
}

unsafe extern "C" fn report_detour(out: *mut u8, ptr: *const u8, len: usize) -> *mut u8 {
   let Some(&original) = REPORT.get() else {
      return out;
   };
   if STANDING_IN.load(Ordering::Acquire) && PID.load(Ordering::Acquire) != 0 {
      // SAFETY: Discord's `&str` for this call.
      let report = unsafe { std::slice::from_raw_parts(ptr, len) };
      let screen = GEOMETRY
         .lock()
         .unwrap_or_else(PoisonError::into_inner)
         .clone();
      if let (Ok(report), Some(screen)) = (std::str::from_utf8(report), screen)
         && let Some(rewritten) = rewrite(report, &screen)
      {
         // A `String`'s heap buffer stays put while the ring moves it.
         let (ptr, len) = (rewritten.as_ptr(), rewritten.len());
         let mut kept = REWRITTEN.lock().unwrap_or_else(PoisonError::into_inner);
         kept.push_back(rewritten);
         if kept.len() > KEPT {
            kept.pop_front();
         }
         drop(kept);
         // SAFETY: the parser's ABI, with a string `REWRITTEN` keeps alive for
         // the next `KEPT` reports, which the D-Bus handler takes one by one.
         return unsafe { original(out, ptr, len) };
      }
   }
   // SAFETY: the same arguments Discord passed.
   unsafe { original(out, ptr, len) }
}

#[cfg(test)]
mod tests {
   use super::*;

   fn screen() -> Screen {
      Screen {
         output: "DP-1".to_owned(),
         width:  2133,
         height: 1200,
         scale:  1.2,
      }
   }

   #[test]
   fn rewrites_a_report_without_a_game() {
      let out = rewrite(r#"{"active":"other","held":"","gen":3,"seq":9}"#, &screen()).unwrap();
      let value: serde_json::Value = serde_json::from_str(&out).unwrap();
      assert_eq!(value["active"], "game");
      assert_eq!(value["gen"], 3);
      assert_eq!(value["seq"], 9);
      assert_eq!(value["held"], "");
      assert_eq!(value["game"]["output"], "DP-1");
      assert_eq!(value["game"]["width"], 2133);
      assert_eq!(value["game"]["x"], 0);
   }

   #[test]
   fn shows_over_discord() {
      let out = rewrite(r#"{"active":"discord","gen":1,"seq":1}"#, &screen()).unwrap();
      assert!(out.contains(r#""active":"game""#));
      let out = rewrite(r#"{"active":"overlay","gen":1,"seq":1}"#, &screen()).unwrap();
      assert!(out.contains(r#""active":"overlay""#));
   }

   #[test]
   fn leaves_a_real_game_alone() {
      let report = r#"{"active":"game","game":{"x":1},"gen":1,"seq":1}"#;
      assert!(rewrite(report, &screen()).is_none());
   }

   #[test]
   fn picks_screens_by_priority() {
      let doctor: Doctor = serde_json::from_str(
         r#"{"outputs":[
            {"name":"DP-2","enabled":true,"priority":2,"size":{"width":2560,"height":1440},"scale":1,"rotation":1},
            {"name":"DP-1","enabled":true,"priority":1,"size":{"width":2560,"height":1440},"scale":1.2,"rotation":1},
            {"name":"HDMI-1","enabled":false,"priority":0,"size":{"width":1920,"height":1080},"scale":1,"rotation":1}
         ]}"#,
      )
      .unwrap();
      let first = pick(doctor.outputs, 1).unwrap();
      assert_eq!(first.output, "DP-1");
      assert_eq!((first.width, first.height), (2133, 1200));
      let doctor: Doctor = serde_json::from_str(
         r#"{"outputs":[{"name":"DP-2","enabled":true,"priority":2,"size":{"width":1440,"height":2560},"scale":1,"rotation":8}]}"#,
      )
      .unwrap();
      let rotated = pick(doctor.outputs, 5).unwrap();
      assert_eq!((rotated.width, rotated.height), (2560, 1440));
   }
}

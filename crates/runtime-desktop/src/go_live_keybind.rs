//! Offers Toggle Screen Share among Settings' keybind actions for the
//! `go-live-keybind` tweak ([`phoenix_sigs::locate::go_live_keybind`]).
//!
//! With no game running, Discord's handler opens the system's screen picker
//! (the portal, which restores the last pick from the token Discord keeps)
//! only where a flag enables it, and otherwise its own Go Live modal in its
//! window, which a keybind pressed over another app never shows. The tweak
//! answers that flag as set for the handler's call alone, and has the picker
//! task ask for a screen where Linux would ask for a window.
//!
//! The press then asks the portal for a screen or a window, and when a plugin
//! kept a pick ([`crate::go_live_pick`]) sends its restore token with
//! `persist_mode` 2 so the portal shares it without asking, keeping the token
//! `Start` answers with for the next press
//! ([`phoenix_sigs::locate::go_live_keybind::go_live_restore`]).

use std::{
   sync::{
      Mutex,
      OnceLock,
      PoisonError,
      atomic::{
         AtomicBool,
         Ordering,
      },
   },
   time::{
      Duration,
      Instant,
   },
};

use phoenix_hook::image::Image;
use phoenix_sigs::locate::go_live_keybind::{
   self,
   GO_LIVE,
   GoLiveRestore,
   SCREEN,
};

use crate::go_live_pick;

/// `fn(out: &mut Vec<u8>, caps: u64) -> &mut Vec<u8>`.
type ActionsFn = unsafe extern "C" fn(*mut RawVec, u64) -> *mut RawVec;
/// `Vec<u8>::push`.
type PushFn = unsafe extern "C" fn(*mut RawVec, u8);
/// `fn(cx) -> bool`, whether the system picker is enabled.
type FlagFn = unsafe extern "C" fn(*mut u8) -> bool;
/// `fn(is_macos, major) -> &'static str`, what the picker task asks for.
type KindFn = unsafe extern "C" fn(u32, u32) -> Str;

/// `fn(out, options, serializer)`, serializing `SelectSources`' options.
/// The rest of the registers pass through untouched.
type SelectFn = unsafe extern "C" fn(usize, *mut u8, usize, usize, usize, usize) -> usize;
/// `fn(&Value) -> Option<&str>`, reading `Start`'s restore token.
type ReplyFn = unsafe extern "C" fn(*const u8) -> Str;
/// `fn(out: &mut Option<String>, ptr, len) -> &mut Option<String>`.
type OwnedFn = unsafe extern "C" fn(*mut usize, *const u8, usize) -> *mut usize;

/// The serializers hooked at most, 4 on 0.1.0.2498.
const SELECTS: usize = 4;
/// How long after a press its portal session still takes the pick.
const ARMED_FOR: Duration = Duration::from_secs(20);
/// `types`: monitors and windows.
const ANY_SOURCE: u32 = 3;
/// `persist_mode`: until the user revokes it.
const PERSIST: u32 = 2;

/// A `&str` returned in `rax` and `rdx`.
#[repr(C)]
struct Str {
   ptr: *const u8,
   len: usize,
}

/// A `Vec<u8>` as the builder lays it out: capacity, pointer, length.
#[repr(C)]
struct RawVec {
   cap: usize,
   ptr: *const u8,
   len: usize,
}

static ACTIONS: OnceLock<ActionsFn> = OnceLock::new();
static PUSH: OnceLock<PushFn> = OnceLock::new();
static FLAG: OnceLock<FlagFn> = OnceLock::new();
static KIND: OnceLock<KindFn> = OnceLock::new();
static READY: AtomicBool = AtomicBool::new(false);
static ON: AtomicBool = AtomicBool::new(false);

static SELECT: [OnceLock<SelectFn>; SELECTS] = [const { OnceLock::new() }; SELECTS];
static REPLY: OnceLock<ReplyFn> = OnceLock::new();
static RESTORE: OnceLock<(GoLiveRestore, OwnedFn)> = OnceLock::new();
/// When the last press started a portal session.
static ARMED: Mutex<Option<Instant>> = Mutex::new(None);
/// Whether that session sent a kept pick's token.
static SENT: AtomicBool = AtomicBool::new(false);

pub fn install(image: &Image<'static>, ix: &crate::located::LazyIndex<'_>) {
   let found = match crate::located::get("go_live_keybind::go_live_keybind", || {
      go_live_keybind::go_live_keybind(ix)
   }) {
      Ok(found) => found,
      Err(err) => {
         log::warn!("go live keybind: {err}");
         return;
      },
   };
   // SAFETY: the locator found `push` as the builder's own push, with this
   // signature.
   let _ = PUSH.set(unsafe { std::mem::transmute::<usize, PushFn>(found.push) });
   // SAFETY: runs before Discord's threads, and the detour has the flag's
   // ABI.
   let flag = unsafe {
      crate::hook_call::<FlagFn>(
         image,
         found.picker,
         flag_detour as *const () as usize,
         "go live keybind picker flag",
      )
   };
   let Some(flag) = flag else {
      return;
   };
   let _ = FLAG.set(flag);
   // SAFETY: runs before Discord's threads, and the detour has the namer's
   // ABI.
   let kind = unsafe {
      crate::hook_call::<KindFn>(
         image,
         found.kind,
         kind_detour as *const () as usize,
         "go live keybind kind",
      )
   };
   let Some(kind) = kind else {
      return;
   };
   let _ = KIND.set(kind);
   // SAFETY: runs before Discord's threads, and the detour has the builder's
   // ABI.
   match unsafe { image.hook_entry(found.actions, actions_detour as *const () as usize) } {
      Ok(trampoline) => {
         // SAFETY: the trampoline replays the displaced instructions and
         // continues in the builder.
         let _ = ACTIONS.set(unsafe { std::mem::transmute::<usize, ActionsFn>(trampoline) });
         READY.store(true, Ordering::Release);
         log::info!(
            "go live keybind: hooked the keybind actions @ {:#x} and the picker flag call @ {:#x}",
            found.actions,
            found.picker
         );
      },
      Err(err) => {
         log::warn!("go live keybind: {err}");
         return;
      },
   }
   install_restore(image, ix);
}

fn install_restore(image: &Image<'static>, ix: &crate::located::LazyIndex<'_>) {
   let found = match crate::located::get("go_live_keybind::go_live_restore", || {
      go_live_keybind::go_live_restore(ix)
   }) {
      Ok(found) => found,
      Err(err) => {
         log::warn!("go live keybind: no kept pick, {err}");
         return;
      },
   };
   if found.select.len() > SELECTS {
      log::warn!(
         "go live keybind: no kept pick, {} option serializers",
         found.select.len()
      );
      return;
   }
   // SAFETY: the locator found the builder, with this signature.
   let owned = unsafe { std::mem::transmute::<usize, OwnedFn>(found.owned) };
   // SAFETY: runs before Discord's threads, and the detour has the reader's
   // ABI.
   let reply = unsafe {
      crate::hook_call::<ReplyFn>(
         image,
         found.reply,
         reply_detour as *const () as usize,
         "go live keybind token reply",
      )
   };
   let Some(reply) = reply else {
      return;
   };
   let _ = REPLY.set(reply);
   let select = found.select.clone();
   let _ = RESTORE.set((found, owned));
   let detours: [unsafe extern "C" fn(usize, *mut u8, usize, usize, usize, usize) -> usize;
      SELECTS] = [
      select_detour::<0>,
      select_detour::<1>,
      select_detour::<2>,
      select_detour::<3>,
   ];
   for (slot, (at, detour)) in select.into_iter().zip(detours).enumerate() {
      // SAFETY: runs before Discord's threads, and the detour has the
      // serializer's ABI.
      match unsafe { image.hook_entry(at, detour as *const () as usize) } {
         Ok(trampoline) => {
            // SAFETY: the trampoline replays the displaced instructions and
            // continues in the serializer.
            let _ = SELECT[slot].set(unsafe { std::mem::transmute::<usize, SelectFn>(trampoline) });
         },
         Err(err) => log::warn!("go live keybind: options serializer @ {at:#x}: {err}"),
      }
   }
   log::info!("go live keybind: hooked the portal's options and its token reply");
}

pub fn ready() -> bool {
   READY.load(Ordering::Acquire)
}

pub fn enable(on: bool) {
   ON.store(on, Ordering::Release);
}

unsafe extern "C" fn flag_detour(cx: *mut u8) -> bool {
   if ON.load(Ordering::Acquire) {
      return true;
   }
   let Some(original) = FLAG.get() else {
      return false;
   };
   // SAFETY: the argument Discord passed.
   unsafe { original(cx) }
}

unsafe extern "C" fn kind_detour(macos: u32, major: u32) -> Str {
   if ON.load(Ordering::Acquire) {
      *ARMED.lock().unwrap_or_else(PoisonError::into_inner) = Some(Instant::now());
      SENT.store(false, Ordering::Release);
      return Str {
         ptr: SCREEN.as_ptr(),
         len: SCREEN.len(),
      };
   }
   let Some(original) = KIND.get() else {
      return Str {
         ptr: SCREEN.as_ptr(),
         len: 0,
      };
   };
   // SAFETY: the arguments Discord passed.
   unsafe { original(macos, major) }
}

unsafe extern "C" fn actions_detour(out: *mut RawVec, caps: u64) -> *mut RawVec {
   let Some(original) = ACTIONS.get() else {
      return out;
   };
   // SAFETY: the same arguments Discord passed.
   let ret = unsafe { original(out, caps) };
   if !ON.load(Ordering::Acquire) {
      return ret;
   }
   let Some(push) = PUSH.get() else {
      return ret;
   };
   // SAFETY: `out` is the `Vec<u8>` the builder just filled.
   let list = unsafe { &*out };
   // SAFETY: a live `Vec<u8>`'s pointer and length.
   let actions = unsafe { std::slice::from_raw_parts(list.ptr, list.len) };
   if !actions.contains(&GO_LIVE) {
      // SAFETY: Discord's push on its own `Vec<u8>`, as the builder calls it.
      unsafe { push(out, GO_LIVE) };
   }
   ret
}

fn armed() -> bool {
   ON.load(Ordering::Acquire)
      && ARMED
         .lock()
         .unwrap_or_else(PoisonError::into_inner)
         .is_some_and(|at| at.elapsed() < ARMED_FOR)
}

unsafe extern "C" fn select_detour<const SLOT: usize>(
   out: usize,
   options: *mut u8,
   a: usize,
   b: usize,
   c: usize,
   d: usize,
) -> usize {
   if armed() && let Some((found, owned)) = RESTORE.get() {
      // SAFETY: `options` is the struct the serializer reads, laid out as the
      // locator decoded it.
      unsafe { take_pick(options, found, *owned) };
   }
   let Some(original) = SELECT[SLOT].get() else {
      return out;
   };
   // SAFETY: the same arguments Discord passed.
   unsafe { original(out, options, a, b, c, d) }
}

/// Asks for monitors and windows, and sends the kept pick's token. A copy
/// serialized again finds its token already set. Each field is checked
/// against the values Discord writes there before it changes.
#[expect(
   clippy::cast_ptr_alignment,
   reason = "every field is read and written unaligned"
)]
unsafe fn take_pick(options: *mut u8, found: &GoLiveRestore, owned: OwnedFn) {
   // SAFETY: the `types` tag and flags inside the options.
   unsafe {
      let tag = options.offset(found.types).cast::<u32>();
      let flags = tag.add(1);
      if tag.read_unaligned() == 1 && (1..=7).contains(&flags.read_unaligned()) {
         flags.write_unaligned(ANY_SOURCE);
      }
   }
   // SAFETY: `restore_token`'s `Option<String>`, whose `cap` is `usize::MAX`
   // for none.
   let token = unsafe { options.offset(found.token).cast::<usize>() };
   // SAFETY: as above.
   if unsafe { token.read_unaligned() } != usize::MAX {
      return;
   }
   // SAFETY: `persist_mode`'s `u32` inside the options.
   let persist = unsafe { options.offset(found.persist).cast::<u32>() };
   // SAFETY: as above.
   if !matches!(unsafe { persist.read_unaligned() }, 0..=PERSIST | u32::MAX) {
      return;
   }
   let Some(kept) = go_live_pick::token() else {
      return;
   };
   // SAFETY: Discord's builder copies the bytes into its own `String`, which
   // the options' drop frees; `persist` is the field checked above.
   unsafe {
      owned(token, kept.as_ptr(), kept.len());
      persist.write_unaligned(PERSIST);
   }
   SENT.store(true, Ordering::Release);
}

unsafe extern "C" fn reply_detour(value: *const u8) -> Str {
   let Some(original) = REPLY.get() else {
      return Str {
         ptr: std::ptr::null(),
         len: 0,
      };
   };
   // SAFETY: the argument Discord passed.
   let read = unsafe { original(value) };
   if SENT.swap(false, Ordering::AcqRel) && !read.ptr.is_null() {
      // SAFETY: the `&str` the reader returned, alive while `value` is.
      let bytes = unsafe { std::slice::from_raw_parts(read.ptr, read.len) };
      if let Ok(token) = std::str::from_utf8(bytes) {
         go_live_pick::refresh(token);
      }
   }
   read
}

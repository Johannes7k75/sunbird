//! The keybind actions Settings offers, which `go-live-keybind` extends with
//! Toggle Screen Share.
//!
//! Settings' Keybinds page lists only the actions in the `Vec<u8>` that
//! `fn(out: &mut Vec<KeybindAction>, caps: u64) -> &mut Vec` builds. It starts
//! from actions 0 to 9, written as one `u64` and one `u16`, and pushes each
//! further action whose capability bits are set. `TOGGLE_GO_LIVE_STREAMING`
//! (13) needs bit 8 and bit 16 or 40. On 0.1.0.2498 Settings never sets bit
//! 40 and takes bit 16 from a media engine check, so on Linux the action can
//! be missing although its keybind handler is there.
//!
//! The handler (the function logging "go live keybind: the running game has
//! no window to stream") streams the running game, or with none opens the
//! system's screen picker only if `fn(cx) -> bool`, the same flag bit 16 comes
//! from, says it is enabled. Otherwise it opens Discord's own Go Live modal in
//! its window. That flag is also read by Settings' capability builder, the
//! function that names `MediaEngineStore.supportsInApp`.
//!
//! The picker task (the function logging "go live keybind: the system picker
//! failed") names what to pick with `fn(is_macos, major) -> &str`, which
//! answers `prepicked:0` on macOS 15 and later and `prepicked:window`
//! everywhere else, so on Linux the portal offers only windows. The task
//! keys the portal's restore token by that name too.

use phoenix_hook::image::Format;

use crate::{
   Found,
   index::{
      Index,
      Isa,
      Op,
      Value,
   },
};

pub const LINUX_ONLY: &str = "Linux only";
pub const X86_ONLY: &str = "arm64 not supported yet";

/// `TOGGLE_GO_LIVE_STREAMING` in `KeybindAction`.
pub const GO_LIVE: u8 = 13;
/// Actions 0 to 7, the list's first eight bytes.
const FIRST: u64 = 0x0706_0504_0302_0100;
/// Actions 8 and 9.
const NEXT: u64 = 0x0908;
/// Steps into the builder where both are written, 10 on 0.1.0.2498.
const HEAD: usize = 16;
/// Actions 14 to 17 (navigation and voice channel switches), added together,
/// which tells the keybind list from other lists of the same first ten.
const NAVIGATION: u64 = 0x1110_0F0E;
/// What the keybind picks on Linux.
const WINDOW: &[u8] = b"prepicked:window";
/// What it picks instead, the name Discord's restore token is kept under for a
/// screen.
pub const SCREEN: &str = "prepicked:screen";
/// The flag getter's most bytes, 16 on 0.1.0.2498.
const FLAG_SIZE: usize = 0x20;

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct GoLiveKeybind {
   /// `fn(out: &mut Vec<u8>, caps: u64) -> &mut Vec<u8>`.
   pub actions: usize,
   /// `Vec<u8>::push(&mut self, value: u8)`, which `actions` calls for each
   /// single action it adds.
   pub push:    usize,
   /// The keybind handler's call to the system picker flag.
   pub picker:  usize,
   /// The picker task's call to the function naming what to pick.
   pub kind:    usize,
}

pub fn go_live_keybind(ix: &Index<'_>) -> Found<GoLiveKeybind> {
   if ix.image.format != Format::Elf {
      return Err(LINUX_ONLY.to_owned());
   }
   if ix.isa == Isa::Aarch64 {
      return Err(X86_ONLY.to_owned());
   }
   let candidates = ix.heads(HEAD, |steps| {
      steps
         .iter()
         .any(|step| matches!(step.op, Op::Imm { value: FIRST, .. }))
         && steps.iter().any(|step| {
            matches!(step.op, Op::Store {
               value: Value::Imm(NEXT),
               size: 2,
               ..
            })
         })
   });
   let actions = candidates
      .iter()
      .filter(|func| {
         func.steps().iter().any(|step| {
            matches!(step.op, Op::Store {
               value: Value::Imm(NAVIGATION),
               size: 4,
               ..
            })
         })
      })
      .collect::<Vec<_>>();
   let [actions] = actions.as_slice() else {
      return Err(format!(
         "keybind action list matched {} times",
         actions.len()
      ));
   };
   let calls = actions.calls();
   let mut counted: Vec<(usize, usize)> = Vec::new();
   for callee in calls {
      match counted.iter_mut().find(|(seen, _)| *seen == callee) {
         Some((_, count)) => *count += 1,
         None => counted.push((callee, 1)),
      }
   }
   // One push per optional single action: camera, Go Live and the last two.
   let pushes = counted
      .iter()
      .filter(|&&(_, count)| count >= 3)
      .map(|&(callee, _)| callee)
      .collect::<Vec<_>>();
   let push = crate::one("keybind action push", &pushes)?;
   Ok(GoLiveKeybind {
      actions: actions.start,
      push,
      picker: picker(ix)?,
      kind: kind(ix)?,
   })
}

/// The picker task's call to the callee that loads `prepicked:window`.
fn kind(ix: &Index<'_>) -> Found<usize> {
   let task = ix
      .literal(b"go live keybind: the system picker failed")
      .one("go live keybind picker task")?;
   let namers = ix
      .literal(WINDOW)
      .iter()
      .map(|func| func.start)
      .collect::<Vec<_>>();
   let mut sites = task
      .calls_at()
      .into_iter()
      .filter(|(_, callee)| namers.contains(callee))
      .map(|(site, _)| site)
      .collect::<Vec<_>>();
   sites.sort_unstable();
   sites.dedup();
   crate::one("go live keybind pick kind call", &sites)
}

/// A getter of one `bool` field behind its argument: a byte load, no calls.
fn is_flag(steps: &[crate::index::Step]) -> bool {
   steps
      .iter()
      .all(|step| !matches!(step.op, Op::Call(_) | Op::Jump(_)))
      && steps
         .iter()
         .filter(|step| matches!(step.op, Op::Load { size: 1, .. }))
         .count()
         == 1
}

/// The handler's call to a small callee that Settings' capability builder
/// calls too: the system picker flag.
fn picker(ix: &Index<'_>) -> Found<usize> {
   let handler = ix
      .literal(b"go live keybind: the running game has no window to stream")
      .one("go live keybind handler")?;
   let builders = ix.literal(b"MediaEngineStore.supportsInApp");
   let shared = builders
      .iter()
      .flat_map(crate::index::Func::calls)
      .collect::<Vec<_>>();
   let mut sites = handler
      .calls_at()
      .into_iter()
      .filter(|&(_, callee)| {
         shared.contains(&callee)
            && ix.function(callee).is_some_and(|func| {
               func.start == callee && func.size() <= FLAG_SIZE && is_flag(&func.steps())
            })
      })
      .map(|(site, _)| site)
      .collect::<Vec<_>>();
   sites.sort_unstable();
   sites.dedup();
   crate::one("go live keybind picker flag call", &sites)
}

/// Where the portal's restore token passes through Discord's Linux capture,
/// which `go-live-keybind` uses to keep one pick across presses.
///
/// Discord serializes the portal's `SelectSources` options from one struct in
/// four copies of the same function (one per serializer), each loading every
/// option's field just before naming its key, so the field offsets come from
/// there: `types` is an `Option<u32>` (a `u32` tag, the flags after it),
/// `persist_mode` a `u32` with `u32::MAX` for none, and `restore_token` an
/// `Option<String>` whose `cap` is `usize::MAX` for none. The session's future
/// reads `Start`'s token with `fn(&Value) -> Option<&str>` (a null pointer for
/// none) and keeps it with `fn(out, ptr, len)`, which builds that same
/// `Option<String>` in Discord's own allocator.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct GoLiveRestore {
   /// The options' serializers, `fn(out, options, serializer)`.
   pub select:  Vec<usize>,
   /// The `types` option's tag, with its flags 4 bytes on.
   pub types:   isize,
   pub persist: isize,
   pub token:   isize,
   /// The session's call reading `Start`'s token as a `&str`.
   pub reply:   usize,
   /// `fn(out: &mut Option<String>, ptr: *const u8, len: usize)`.
   pub owned:   usize,
}

/// The most steps between a field's address and its key.
const FIELD_REACH: usize = 6;
/// The most bytes of the token reader and of the builder, 27 and 28 on
/// 0.1.0.2498.
const SMALL: usize = 0x40;

pub fn go_live_restore(ix: &Index<'_>) -> Found<GoLiveRestore> {
   if ix.image.format != Format::Elf {
      return Err(LINUX_ONLY.to_owned());
   }
   if ix.isa == Isa::Aarch64 {
      return Err(X86_ONLY.to_owned());
   }
   let types = ix.text(b"types");
   let persist = ix.text(b"persist_mode");
   let token = ix.text(b"restore_token");
   let sp = ix.isa.sp();
   let field = |steps: &[crate::index::Step], keys: &[usize]| -> Option<isize> {
      let key = steps.iter().position(
         |step| matches!(step.op, Op::Addr { target, .. } if keys.contains(&target)),
      )?;
      steps[key.saturating_sub(FIELD_REACH)..key]
         .iter()
         .rev()
         .find_map(|step| {
            match step.op {
               Op::Offset { base, offset, .. } if base != sp && offset > 0 => Some(offset),
               _ => None,
            }
         })
   };
   let mut select = Vec::new();
   let mut layout = None;
   for func in ix
      .literal(b"persist_mode")
      .and(&ix.literal(b"cursor_mode"))
      .iter()
   {
      let steps = func.steps();
      let (Some(types), Some(persist), Some(token)) = (
         field(&steps, &types),
         field(&steps, &persist),
         field(&steps, &token),
      ) else {
         continue;
      };
      match layout {
         None => layout = Some((types, persist, token)),
         Some(seen) if seen == (types, persist, token) => {},
         Some(seen) => {
            return Err(format!(
               "SelectSources serializers disagree: {seen:x?} and {:x?}",
               (types, persist, token)
            ));
         },
      }
      select.push(func.start);
   }
   let Some((types, persist, token_at)) = layout else {
      return Err("no SelectSources options serializer".to_owned());
   };
   select.sort_unstable();
   select.dedup();

   // The serializers name the options struct too.
   let session = ix
      .literal(b"restore_token")
      .and(&ix.literal(b"SelectSources"))
      .filter(|func| !select.contains(&func.start))
      .one("portal session")?;
   let key = session
      .steps()
      .iter()
      .find(|step| matches!(step.op, Op::Addr { target, .. } if token.contains(&target)))
      .map(|step| step.at)
      .ok_or("portal session reads no restore_token")?;
   let mut after = session
      .calls_at()
      .into_iter()
      .filter(|&(site, _)| site > key)
      .collect::<Vec<_>>();
   after.sort_unstable();
   // The lookup, its conversion, the `&str` read and the builder.
   let [_, _, (reply, read), (_, owned), ..] = after.as_slice() else {
      return Err("portal session's token read ends early".to_owned());
   };
   for (what, callee) in [("token read", *read), ("token builder", *owned)] {
      if !ix
         .function(callee)
         .is_some_and(|func| func.start == callee && func.size() <= SMALL)
      {
         return Err(format!("portal session's {what} {callee:#x} is not a small function"));
      }
   }
   Ok(GoLiveRestore {
      select,
      types,
      persist,
      token: token_at,
      reply: *reply,
      owned: *owned,
   })
}

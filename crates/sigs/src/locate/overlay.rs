//! The in-game overlay's target and the `KWin` script's reports, which
//! `overlay-anywhere` uses to open the overlay over a screen when no game is
//! tracked.
//!
//! Linux Phoenix opens its overlay only for the pid a game observer hands it.
//! That observer (the function logging "overlay: game pid") asks one getter,
//! `fn(out: &mut Target, cx) -> &mut Target`, for the running game's pid and
//! overlay method. `Target` is 12 bytes: the pid, the method at 4, flags at 5
//! to 10, and at 11 whether the method came back empty, 2 meaning no game.
//! The getter resolves the method by calling `fn() -> u8`, the global overlay
//! mode, and then `fn(pid, requested, 0, enabled, cx) -> (method, empty)`.
//!
//! The observer then looks the pid up among the running games, through a
//! pointer slot, with `fn(out: &mut Option<RunningGame>, games, pid)`, and
//! closes the overlay unless that finds one. `RunningGame` is 0x108 bytes,
//! the pid at 0xF8, and `None` is 2 in its first word.
//!
//! Where the game's window is and what has focus come from the `KWin` script's
//! `Report` JSON, parsed by one `serde_json::from_str::<Report>(out, ptr,
//! len)` in the D-Bus handler that logs "an unreadable report".

use phoenix_hook::image::Format;

use crate::{
   Found,
   index::{
      Func,
      Index,
      Isa,
      Op,
      Value,
   },
};

pub const LINUX_ONLY: &str = "Linux only";
pub const X86_ONLY: &str = "arm64 not supported yet";

/// `Target`'s byte saying no game is running.
pub const NO_GAME: u8 = 2;
/// Where `Target` keeps that byte.
pub const TAG: isize = 0xB;
/// The flags the getter stores at 5 and 6 in one `u16`.
const FLAGS: u64 = 0x101;
/// Steps between the window fetch and the focus test, 9 on 0.1.0.2498.
const GATE_REACH: usize = 12;

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Overlay {
   /// `fn(out: &mut Target, cx) -> &mut Target`.
   pub target:  usize,
   /// Every direct call to `target`. Hooks take these, since sunhook cannot
   /// rewrite the getter's own opening.
   pub sites:   Vec<usize>,
   /// `fn() -> u8`, the overlay mode the getter reads.
   pub mode:    usize,
   /// `fn(pid: u32, requested: u8, 0, enabled: bool, cx) -> (u8, bool)`.
   pub resolve: usize,
   /// `serde_json::from_str::<Report>(out, ptr, len)`.
   pub report:  usize,
   /// The pointer slot every caller of the running game lookup goes through.
   pub lookup:  usize,
   /// The call in the overlay's visibility gate that fetches Discord's own
   /// windows, which hide the overlay while one of them is focused.
   pub focus:   usize,
}

pub fn overlay(ix: &Index<'_>) -> Found<Overlay> {
   if ix.image.format != Format::Elf {
      return Err(LINUX_ONLY.to_owned());
   }
   if ix.isa == Isa::Aarch64 {
      return Err(X86_ONLY.to_owned());
   }
   let observer = ix
      .literal(b"overlay: game pid")
      .one("overlay game pid observer")?;
   let target = target(ix, &observer)?;
   let steps = target.steps();
   let resolve = steps
      .iter()
      .enumerate()
      .filter_map(|(at, step)| {
         let Op::Call(callee) = step.op else {
            return None;
         };
         steps[at + 1..]
            .iter()
            .take(8)
            .any(|next| {
               matches!(next.op, Op::Store {
                  value: Value::Imm(FLAGS),
                  offset: 5,
                  size: 2,
                  ..
               })
            })
            .then_some(callee)
      })
      .collect::<Vec<_>>();
   let resolve = crate::one("overlay method resolver", &dedup(resolve))?;
   let mode = target
      .calls()
      .into_iter()
      .filter(|&callee| is_mode(ix, callee))
      .collect::<Vec<_>>();
   let mode = crate::one("overlay mode", &dedup(mode))?;
   let sites = ix.call_sites(target.start);
   if sites.is_empty() || sites.len() > 8 {
      return Err(format!(
         "the overlay target getter has {} call sites",
         sites.len()
      ));
   }
   Ok(Overlay {
      target: target.start,
      sites,
      mode,
      resolve,
      report: report(ix)?,
      lookup: lookup(ix, &observer)?,
      focus: focus(ix)?,
   })
}

/// In the controller that logs the overlay shown, the callee that tests a
/// byte flag of each of Discord's windows for 1, and the call before that
/// test, which fetches them.
fn focus(ix: &Index<'_>) -> Found<usize> {
   let controller = ix
      .literal(b"overlay: shown over game pid")
      .one("overlay controller")?;
   let sites = controller
      .calls()
      .into_iter()
      .filter_map(|callee| {
         let gate = ix.function(callee)?;
         if gate.start != callee || gate.size() > 0x100 {
            return None;
         }
         let steps = gate.steps();
         let test = steps.iter().position(|step| {
            matches!(step.op, Op::CmpMem {
               size: 1,
               value: 1,
               ..
            })
         })?;
         steps[test.saturating_sub(GATE_REACH)..test]
            .iter()
            .rev()
            .find(|step| matches!(step.op, Op::Call(_)))
            .map(|step| step.at)
      })
      .collect::<Vec<_>>();
   crate::one("overlay focused window fetch", &dedup(sites))
}

/// The observer's callee that also makes its first call and stores
/// [`NO_GAME`] at [`TAG`].
fn target<'ix>(ix: &'ix Index<'ix>, observer: &Func<'ix>) -> Found<Func<'ix>> {
   let first = observer.call(0)?.start;
   let targets = observer
      .calls()
      .into_iter()
      .filter(|&callee| {
         ix.function(callee).is_some_and(|func| {
            func.start == callee
               && func.calls().contains(&first)
               && func.steps().iter().any(|step| {
                  matches!(
                     step.op,
                     Op::Store {
                        value: Value::Imm(value),
                        offset: TAG,
                        size: 1,
                        ..
                     } if value == u64::from(NO_GAME)
                  )
               })
         })
      })
      .collect::<Vec<_>>();
   ix.func(crate::one("overlay target getter", &dedup(targets))?)
}

/// The small call in the report handler whose result is checked for -2,
/// where `Result<Report, Error>` keeps its error.
fn report(ix: &Index<'_>) -> Found<usize> {
   let handler = ix
      .literal(b"overlay: an unreadable report from the KWin script")
      .one("KWin report handler")?;
   let steps = handler.steps();
   let report = steps
      .iter()
      .enumerate()
      .filter_map(|(at, step)| {
         let Op::Call(callee) = step.op else {
            return None;
         };
         let small = ix
            .function(callee)
            .is_some_and(|func| func.start == callee && func.size() <= 0x60);
         let checked = steps[at + 1..].iter().take(3).any(
            |next| matches!(next.op, Op::Cmp { value, .. } if value == (-2_i64).cast_unsigned()),
         );
         (small && checked).then_some(callee)
      })
      .collect::<Vec<_>>();
   crate::one("KWin report parser", &dedup(report))
}

/// The slot of the call the observer makes twice and checks for 2, `None`.
fn lookup(ix: &Index<'_>, observer: &Func<'_>) -> Found<usize> {
   let steps = observer.steps();
   let lookups = steps
      .iter()
      .enumerate()
      .filter_map(|(at, step)| {
         let Op::Call(_) = step.op else {
            return None;
         };
         let slot = super::settings::call_slot(ix, step)?;
         let checked = steps[at + 1..].iter().take(3).any(|next| {
            matches!(
               next.op,
               Op::Cmp { value: 2, .. }
                  | Op::CmpMem {
                     value: 2,
                     size: 8,
                     ..
                  }
            )
         });
         checked.then_some(slot)
      })
      .collect::<Vec<_>>();
   // Once before the method check and once after.
   let twice = lookups
      .iter()
      .copied()
      .filter(|&slot| lookups.iter().filter(|&&other| other == slot).count() >= 2)
      .collect::<Vec<_>>();
   crate::one("running game lookup slot", &dedup(twice))
}

fn dedup(mut found: Vec<usize>) -> Vec<usize> {
   found.sort_unstable();
   found.dedup();
   found
}

/// The overlay mode getter: a few instructions that load a global byte and
/// compare it with 3, its cached-or-unset bound.
fn is_mode(ix: &Index<'_>, start: usize) -> bool {
   let Some(func) = ix.function(start) else {
      return false;
   };
   if func.start != start || func.size() > 0x30 {
      return false;
   }
   let steps = func.steps();
   matches!(
      steps.first().map(|step| step.op),
      Some(Op::Global { store: false, .. })
   ) && steps
      .iter()
      .any(|step| matches!(step.op, Op::Cmp { value: 3, .. }))
}

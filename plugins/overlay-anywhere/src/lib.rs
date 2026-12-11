use std::cell::RefCell;

use sunbird::plugin::{
   log::{
      Level,
      write,
   },
   tweaks::{
      Held,
      take,
   },
};

#[derive(sunbird_sdk::Settings)]
struct Options {
   #[setting(
      key = "screen",
      title = "Screen",
      description = "The screen the overlay opens over while no game runs, 1 being KDE's primary. \
                     A change applies when focus next moves between windows",
      default = 1.0
   )]
   screen: f64,
   #[setting(
      key = "over_games",
      title = "Keep the overlay over games while Discord is focused",
      description = "Discord hides the overlay over a running game while one of its windows is \
                     focused. This keeps it up",
      default = false,
      tweak = OverlayOverGames
   )]
   #[expect(dead_code, reason = "the host reads this switch itself")]
   over_games: bool,
}

thread_local! {
   static HELD: RefCell<Option<Held>> = const { RefCell::new(None) };
}

fn apply(screen: f64) {
   #[expect(
      clippy::cast_possible_truncation,
      clippy::cast_sign_loss,
      reason = "clamped to 1..=16 first"
   )]
   let screen = screen.round().clamp(1.0, 16.0) as u8;
   match take(&sunbird_sdk::overlay_anywhere(screen)) {
      // The newest hold wins, so the old one goes after the new one is taken.
      Ok(held) => HELD.set(Some(held)),
      Err(err) => write(Level::Warn, &format!("overlay anywhere: {}", err.name())),
   }
}

struct OverlayAnywhere;

#[sunbird_sdk::plugin(
   platform: "desktop",
   settings: Options,
   grants: [],
   description: "Opens the in-game overlay over a screen when no game is running (Linux, KDE)",
   version: "0.2.0",
   author: "Johannes7k75",
)]
impl Plugin for OverlayAnywhere {
   async fn init() -> Result<(), String> {
      apply(Options::load().screen);
      Ok(())
   }

   async fn setting_changed(_key: OptionsKey, options: Options) {
      apply(options.screen);
   }
}

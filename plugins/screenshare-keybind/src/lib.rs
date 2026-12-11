use std::cell::RefCell;

use sunbird::plugin::{
   log::{
      Level,
      write,
   },
   screenshare::{
      self,
      Source,
   },
   settings::{
      self,
      Kind,
      Spec,
   },
   tweaks::{
      Held,
      take,
   },
   ui::toast,
};
use sunbird_sdk::Tweak;

const PICK_KEY: &str = "pick";
const FORGET_KEY: &str = "forget";

thread_local! {
   static HELD: RefCell<Option<Held>> = const { RefCell::new(None) };
}

/// The settings page, which describes the kept pick and offers to drop it.
fn define() {
   let chosen = screenshare::chosen();
   let description = match chosen {
      Some(Source::Monitor) => "Toggle Screen Share shares the screen chosen here without asking",
      Some(Source::Window) => "Toggle Screen Share shares the window chosen here without asking",
      None => {
         "Optional. Without a choice here, every Toggle Screen Share press asks which screen \
          or window to share"
      },
   };
   let mut specs = vec![Spec {
      key:         PICK_KEY.to_owned(),
      title:       "Choose screen or window".to_owned(),
      description: Some(description.to_owned()),
      kind:        Kind::Button(None),
   }];
   if chosen.is_some() {
      specs.push(Spec {
         key:         FORGET_KEY.to_owned(),
         title:       "Ask every time".to_owned(),
         description: Some("Forgets the choice, so every press asks again".to_owned()),
         kind:        Kind::Button(None),
      });
   }
   settings::define(&specs);
}

struct ScreenshareKeybind;

#[sunbird_sdk::plugin(
   platform: "desktop",
   grants: [],
   description: "Adds Toggle Screen Share to Settings > Keybinds, optionally with a screen or window chosen in advance (Linux)",
   version: "0.2.0",
   author: "Johannes7k75",
)]
impl Plugin for ScreenshareKeybind {
   async fn init() -> Result<(), String> {
      match take(Tweak::GoLiveKeybind.name()) {
         Ok(held) => HELD.set(Some(held)),
         Err(err) => {
            write(
               Level::Warn,
               &format!("no Toggle Screen Share keybind here: {}", err.name()),
            );
         },
      }
      define();
      Ok(())
   }

   async fn setting_pressed(key: String) {
      match key.as_str() {
         PICK_KEY => {
            match screenshare::pick().await {
               Ok(Some(Source::Monitor)) => toast("Toggle Screen Share will share that screen"),
               Ok(Some(Source::Window)) => toast("Toggle Screen Share will share that window"),
               Ok(None) => {},
               Err(err) => toast(&err),
            }
         },
         FORGET_KEY => {
            screenshare::forget();
            toast("Toggle Screen Share will ask every time");
         },
         _ => return,
      }
      define();
   }
}

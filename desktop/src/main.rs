//! onerig in a window of its own: every open session, its feed and its agents,
//! over the same local address the web page uses
//! (docs/designs/desktop/design_draft.md).
//!
//! `onerig-desktop [host:port]`. A debug build also draws without a window:
//! `cargo run -- --snap window.png --scene live`.

// A window, not a console, when it is started from the desktop.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod link;
mod scenes;
mod state;
mod view;

use rune::{App, AppSpec, Attention, WindowHandle};

use link::Link;
use state::State;

/// The address the README's example uses on the same computer.
const ADDRESS: &str = "127.0.0.1:8765";
const SIZE: (f32, f32) = (1240.0, 760.0);

fn address() -> String {
    let given = std::env::args().nth(1).filter(|arg| !arg.starts_with('-'));
    given.unwrap_or_else(|| ADDRESS.into())
}

fn app() -> App<State> {
    App::new(AppSpec {
        min_size: Some((980.0, 520.0)),
        on_key: Some(state::on_key),
        scenes: scenes::ALL,
        ..AppSpec::new("onerig", SIZE, State::default, view::view)
    })
}

fn main() {
    let address = address();
    let app = app();
    let handle = app.handle();
    let link = Link::new(&address);
    app.init(move || State {
        address,
        ..State::default()
    })
    .on_window(move |window: &WindowHandle| {
        if !rune::is_headless() {
            let window = window.clone();
            let call = move || window.request_attention(Some(Attention::Informational));
            link::start(link.clone(), handle.clone(), call);
        }
    })
    .run();
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::{Receiver, channel};

    use rune::{Env, Key, KeyEvent, Mods, Runtime};

    use super::*;
    use state::{Ask, PROMPT};

    /// The window without a screen, on the made-up sessions.
    struct Window {
        run: Runtime<State>,
        asked: Receiver<Ask>,
    }

    impl Window {
        fn open() -> Self {
            let env = Env {
                system_dark: true,
                scale: 1.0,
            };
            let mut run = app().headless_runtime(SIZE, env);
            let (asks, asked) = channel();
            run.state.asks = Some(asks);
            run.frame(0.0);
            let mut window = Self { run, asked };
            window.change(scenes::live);
            window
        }

        fn draw(&mut self) {
            self.run.frame(1.0);
        }

        fn change(&mut self, by: impl FnOnce(&mut State)) {
            self.run.update(|state, _| by(state));
            self.draw();
        }

        fn press(&mut self, key: Key) {
            self.press_with(key, Mods::NONE);
        }

        fn press_with(&mut self, key: Key, mods: Mods) {
            self.run.key(KeyEvent { key, mods });
            self.draw();
        }

        fn write(&mut self, letters: &str) {
            for letter in letters.chars() {
                self.press(Key::Text(letter.to_string()));
            }
        }

        fn click(&mut self, key: &str) {
            let (x, y) = self.run.find(key).expect(key);
            self.run.pointer_down(x, y);
            self.run.pointer_up(x, y);
            self.draw();
        }

        fn line(&self) -> String {
            match self.asked.try_recv() {
                Ok(Ask::Send { text, .. }) => text,
                other => panic!("no line was sent: {other:?}"),
            }
        }
    }

    #[test]
    fn letters_are_keys_until_the_message_field_has_the_focus() {
        let mut window = Window::open();
        window.write("m");
        window.write("d2");
        assert_eq!(window.run.state.prompt.text, "d2");
        assert!(window.run.state.diff.is_none());
        window.press(Key::Enter);
        assert_eq!(window.line(), "d2");
        window.press(Key::Escape);
        window.write("2");
        assert_eq!(window.run.state.selected, "b");
        window.write("k");
        assert_eq!(window.run.state.selected, "a");
        window.write("d");
        assert!(window.run.find("diff-lines").is_some());
        window.press(Key::Escape);
        assert!(window.run.find("feed-lines").is_some());
    }

    /// A Turkish or German keyboard types `[` with AltGr, which arrives as
    /// Ctrl and Alt.
    #[cfg(not(target_os = "macos"))]
    #[test]
    fn a_letter_typed_with_altgr_is_a_key_and_one_held_with_alt_is_not() {
        let alt = Mods {
            alt: true,
            ..Mods::NONE
        };
        let altgr = Mods {
            cmd: true,
            ctrl: true,
            alt: true,
            ..Mods::NONE
        };
        let mut window = Window::open();
        window.press_with(Key::Text("d".into()), alt);
        assert!(window.run.state.diff.is_none());
        window.write("d");
        window.press_with(Key::Text("[".into()), altgr);
        let diff = window.run.state.diff.as_ref();
        assert_eq!(diff.and_then(|diff| diff.task), Some(2));
    }

    #[test]
    fn a_slash_starts_a_command() {
        let mut window = Window::open();
        window.write("/status");
        assert_eq!(window.run.state.prompt.text, "/status");
        assert!(window.run.find(PROMPT).is_some());
        window.press(Key::Enter);
        assert_eq!(window.line(), "/status");
    }

    #[test]
    fn the_buttons_approve_a_plan_and_stop_a_run_after_a_second_press() {
        let mut window = Window::open();
        window.click("do-Stop");
        assert!(window.asked.try_recv().is_err());
        window.click("do-Really stop");
        assert_eq!(window.line(), "/stop");
        window.click("session-b");
        assert!(
            window.run.find("do-Approve plan").is_none(),
            "not the target"
        );
        window.click("do-Target");
        assert_eq!(window.line(), "/tab 2");
        window.change(|state| {
            state.tabs[0].target = false;
            state.tabs[1].target = true;
        });
        window.click("do-Approve plan");
        assert_eq!(window.line(), "/go tyio");
    }

    #[test]
    fn the_pairing_code_is_typed_without_a_click() {
        let mut window = Window::open();
        window.change(State::unpaired);
        window.write("123456");
        window.press(Key::Enter);
        assert_eq!(window.asked.try_recv(), Ok(Ask::Pair("123456".into())));
    }

    #[test]
    fn every_scene_draws() {
        for (name, scene) in scenes::ALL {
            let mut window = Window::open();
            window.change(scene);
            assert!(!window.run.state.address.is_empty(), "{name}");
        }
    }
}

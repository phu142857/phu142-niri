use niri_config::Config;
use smithay::backend::input::{InputTime, KeyState, Keycode};
use smithay::utils::{Logical, Point};

use super::test_input_backend::{TestInputBackend, TestKeyboardKeyEvent};
use super::*;

const LEFT_ALT: u32 = 64;
const LEFT_SUPER: u32 = 133;
const ESCAPE: u32 = 9;
const RETURN: u32 = 36;

/// Two windows on the first output: the second one on the stage, the first one in the strip.
fn set_up(outputs: u8) -> Fixture {
    let config = r#"
        layout {
            border {
                off
            }
            stage-manager {
                proportion-vertical 1.0
            }
        }
        binds {
            Super+Alt+Return { toggle-keyboard-pointer; }
        }
        "#;
    let mut f = Fixture::with_config(Config::parse_mem(config).unwrap());
    for n in 1..=outputs {
        f.add_output(n, (1920, 1080));
    }
    f.niri_focus_output(1);

    let id = f.add_client();
    for _ in 0..2 {
        let window = f.client(id).create_window();
        let surface = window.surface.clone();
        window.commit();
        f.roundtrip(id);
        let window = f.client(id).window(&surface);
        window.attach_new_buffer();
        window.set_size(400, 300);
        window.ack_last_and_commit();
        f.double_roundtrip(id);
    }
    f
}

/// Whether the focused window is in the strip.
fn focus_is_cast(f: &mut Fixture) -> bool {
    let layout = &f.niri().layout;
    let mapped = layout.focus().expect("a window must be focused");
    layout.is_stage_manager_strip_window(&mapped.window)
}

fn move_pointer(f: &mut Fixture, from: (f64, f64), to: (f64, f64)) {
    let to: Point<f64, Logical> = Point::from(to);
    let under = f.niri().contents_under(to);
    f.niri()
        .handle_focus_follows_mouse(Point::from(from), &under);
}

fn key(f: &mut Fixture, code: u32, state: KeyState) {
    let event = TestKeyboardKeyEvent {
        time: InputTime::now(),
        code: Keycode::new(code),
        state,
        count: 1,
    };
    f.niri_state().process_input_event::<TestInputBackend>(
        smithay::backend::input::InputEvent::Keyboard { event },
    );
}

fn press(f: &mut Fixture, codes: &[u32]) {
    for code in codes {
        key(f, *code, KeyState::Pressed);
    }
    for code in codes.iter().rev() {
        key(f, *code, KeyState::Released);
    }
}

#[test]
fn pointer_motion_keeps_focus_in_the_strip() {
    let mut f = set_up(1);
    assert!(!focus_is_cast(&mut f));

    f.niri().layout.active_workspace_mut().unwrap().focus_left();
    assert!(focus_is_cast(&mut f));

    move_pointer(&mut f, (1000., 500.), (1001., 500.));
    assert!(focus_is_cast(&mut f));
}

#[test]
fn pointer_entering_another_output_focuses_it() {
    let mut f = set_up(2);
    let (first, second) = (f.niri_output(1), f.niri_output(2));
    assert_eq!(f.niri().layout.active_output(), Some(&first));

    move_pointer(&mut f, (1919., 500.), (1921., 500.));
    assert_eq!(f.niri().layout.active_output(), Some(&second));

    move_pointer(&mut f, (1921., 500.), (1919., 500.));
    assert_eq!(f.niri().layout.active_output(), Some(&first));
}

#[test]
fn keyboard_pointer_click_brings_thumbnail_to_stage() {
    let mut f = set_up(1);
    let main = f.niri().layout.focus().unwrap().id();

    f.niri_state().move_cursor(Point::from((100., 60.)));
    f.niri_state().activate_keyboard_pointer();
    press(&mut f, &[RETURN]);

    assert!(!focus_is_cast(&mut f));
    assert_ne!(f.niri().layout.focus().unwrap().id(), main);
}

#[test]
fn keyboard_pointer_bind_toggles_the_mode_both_ways() {
    let mut f = set_up(1);
    let toggle = [LEFT_SUPER, LEFT_ALT, RETURN];

    press(&mut f, &toggle);
    assert!(f.niri().keyboard_pointer.active);
    press(&mut f, &toggle);
    assert!(!f.niri().keyboard_pointer.active);

    press(&mut f, &toggle);
    assert!(f.niri().keyboard_pointer.active);
    press(&mut f, &[ESCAPE]);
    assert!(!f.niri().keyboard_pointer.active);
}

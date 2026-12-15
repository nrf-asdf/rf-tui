//! The "which radio?" list (spec G1, §5.1-2): rows from `describe`, Enter picks, Esc cancels, drawn at any size.
use dm32_proto::identify::Firmware;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use rf_tui::radio_search::{Candidate, describe};
use rf_tui::sim;
use rf_tui::tui::radio_choice::{Chose, RadioChoice};

fn two() -> Vec<Candidate> {
    let fw: Firmware = sim::connect(sim::SIM_PORT).unwrap();
    vec![
        Candidate {
            port: "/dev/cu.wchusbserial-1".into(),
            firmware: fw.clone(),
        },
        Candidate {
            port: "/dev/cu.wchusbserial-2".into(),
            firmware: fw,
        },
    ]
}

fn press(c: &mut RadioChoice, code: KeyCode) -> Chose {
    c.key(KeyEvent::new(code, KeyModifiers::NONE))
}

fn draw(c: &RadioChoice, w: u16, h: u16) -> String {
    let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
    term.draw(|f| c.draw(f, f.area())).unwrap();
    let buf = term.backend().buffer().clone();
    (0..buf.area.height)
        .map(|y| {
            (0..buf.area.width)
                .map(|x| buf[(x, y)].symbol().to_string())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn radio_choice_draws_tiny() {
    let mut c = RadioChoice::open("Which radio?".into(), two());
    draw(&c, 20, 6);
    draw(&c, 1, 1);
    let big = draw(&c, 80, 24);
    assert!(big.contains("/dev/cu.wchusbserial-2"), "{big}");
    assert!(matches!(press(&mut c, KeyCode::Esc), Chose::Cancelled));
}

#[test]
fn rows_are_describe() {
    let radios = two();
    let c = RadioChoice::open("Which radio?".into(), radios.clone());
    let want: Vec<String> = radios.iter().map(describe).collect();
    assert_eq!(c.rows(), want);
}

#[test]
fn enter_picks_the_row_under_the_cursor() {
    let mut c = RadioChoice::open("Which radio?".into(), two());
    assert!(matches!(press(&mut c, KeyCode::Down), Chose::Pending));
    // past the end stays on the last
    press(&mut c, KeyCode::Down);
    match press(&mut c, KeyCode::Enter) {
        Chose::Picked(p) => assert_eq!(p.port, "/dev/cu.wchusbserial-2"),
        other => panic!("{other:?}"),
    }
    press(&mut c, KeyCode::Up);
    match press(&mut c, KeyCode::Enter) {
        Chose::Picked(p) => assert_eq!(p.port, "/dev/cu.wchusbserial-1"),
        other => panic!("{other:?}"),
    }
}

#[test]
fn empty_list_picks_nothing() {
    let mut c = RadioChoice::open("Which radio?".into(), Vec::new());
    assert!(matches!(press(&mut c, KeyCode::Enter), Chose::Pending));
    draw(&c, 20, 6);
}

//! Drive the whole app against scratch repositories, drawing into a test
//! backend and sending it the same mouse and key events a terminal would.

use crate::common;

use std::collections::HashSet;
use std::time::{Duration, Instant};

use crossterm::event::{Event, KeyCode, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::layout::Rect;
use ratatui::style::Color;

use bstr::BString;
use common::Scratch;
use common::ui::Ui;
use tergi::app::cmd::{ActionDef, Cmd, Context, Menu, Overlay, PullMode, SideKey, SideRow, Unit};
use tergi::app::doc::{Row, Section, Source};
use tergi::app::input::{Target, palette_filter};
use tergi::app::planner::PlanAction;
use tergi::app::{After, AppEvent, DETAIL_GRACE, Focus, HISTORY_ROW_HEIGHT};
use tergi::highlight::Kind;
use tergi::theme::{TerminalColors, Theme};
use tergi::ui::draw::draw;
use tergi::ui::textarea::Mode;
use tergi::ui::wheel::SCROLL_LOCK;
use tergi::util::fs_path;

fn repo_with_change() -> Scratch {
    let s = Scratch::new();
    write_change(&s);
    s
}

/// Two commits, and a change on top of them.
fn write_change(s: &Scratch) {
    s.write("notes.txt", "one\ntwo\nthree\n");
    s.commit_all("Add notes");
    s.write("notes.txt", "one\ntwo\nthree\nfour\n");
    s.commit_all("Add a fourth note");
    s.write("notes.txt", "one\n2\nthree\nfour\n");
}

#[test]
fn shows_history_and_working_directory() {
    let s = repo_with_change();
    let mut ui = Ui::open(&s);
    ui.wait_loaded(2);
    let screen = ui.screen();
    for text in [
        "Working directory",
        "1 change",
        "Add a fourth note",
        "Add notes",
        "Unstaged changes (1)",
        "notes.txt",
    ] {
        assert!(screen.contains(text), "missing {text:?}\n{screen}");
    }
}

/// Right-click a row in the detail pane and choose the menu item with the
/// key `c`.
fn menu_on_row(ui: &mut Ui, row: impl Fn(&Ui, &Row) -> bool, c: char) {
    let at = ui.doc_row(|r| row(ui, r));
    ui.click(MouseButton::Right, at);
    assert!(
        matches!(ui.app.overlays.last(), Some(Overlay::Menu(_))),
        "{}",
        ui.screen()
    );
    ui.key(KeyCode::Char(c));
}

#[test]
fn staging_from_the_menu_stages_the_file() {
    let s = repo_with_change();
    let mut ui = Ui::open(&s);
    ui.wait_loaded(2);
    menu_on_row(&mut ui, |_, r| matches!(r, Row::File { .. }), ' ');
    ui.wait("the file to show as staged", |u| {
        u.screen().contains("Staged changes (1)")
    });
    assert_eq!(
        s.sh(&["diff", "--cached", "--name-only"]).trim(),
        "notes.txt"
    );
    assert_eq!(s.sh(&["diff", "--name-only"]).trim(), "");
}

/// A staged rename shows as one file. Unstaging it puts back the file it
/// deleted, as well as unstaging the new one.
#[test]
fn unstaging_a_staged_rename_unstages_both_paths() {
    let s = Scratch::new();
    s.write("old.txt", "one\ntwo\nthree\nfour\n");
    s.commit_all("Add old.txt");
    s.sh(&["mv", "old.txt", "new.txt"]);
    let mut ui = Ui::open(&s);
    ui.wait_loaded(1);
    ui.wait("the rename", |u| u.screen().contains("Staged changes (1)"));
    assert!(ui.screen().contains("old.txt → new.txt"), "{}", ui.screen());
    menu_on_row(
        &mut ui,
        |_, r| {
            matches!(
                r,
                Row::File {
                    sec: Section::Staged,
                    ..
                }
            )
        },
        ' ',
    );
    ui.wait("the rename to be unstaged", |u| {
        u.app.section_files(Section::Staged).is_empty()
    });
    assert_eq!(s.sh(&["status", "--porcelain"]), " D old.txt\n?? new.txt\n");
}

/// Stashing a staged rename stashes the deletion of the old path with it,
/// so that applying the stash renames the file again.
#[test]
fn stashing_a_staged_rename_stashes_both_paths() {
    let s = Scratch::new();
    s.write("old.txt", "one\ntwo\nthree\nfour\n");
    s.commit_all("Add old.txt");
    s.sh(&["mv", "old.txt", "new.txt"]);
    s.write("new.txt", "one\ntwo\nthree\nfour\nfive\n");
    let mut ui = Ui::open(&s);
    ui.wait_loaded(1);
    ui.wait("the rename", |u| u.screen().contains("Staged changes (1)"));
    ui.run_cmd(Cmd::StashFile("new.txt".into()));
    ui.draw();
    assert!(
        ui.screen().contains("Stash old.txt → new.txt"),
        "{}",
        ui.screen()
    );
    ui.key(KeyCode::Enter);
    ui.settle();
    ui.wait("the stash", |u| {
        u.app.workdir.as_ref().is_some_and(|w| w.status.is_clean())
    });
    assert_eq!(s.sh(&["status", "--porcelain"]), "");
    assert_eq!(
        s.sh(&["diff", "--name-status", "-M", "HEAD", "stash@{0}^2"]),
        "R100\told.txt\tnew.txt\n"
    );
    s.sh(&["stash", "pop", "-q", "--index"]);
    assert_eq!(s.sh(&["status", "--porcelain"]), "RM old.txt -> new.txt\n");
}

/// Files whose names aren't UTF-8, in a repository whose path isn't
/// either. Two of the names look the same on screen, so the app has to
/// tell them apart by their bytes.
#[test]
fn stages_and_discards_files_whose_names_are_not_utf8() {
    if !common::non_utf8_file_names() {
        eprintln!("skipped: this file system rejects names that aren't UTF-8");
        return;
    }
    let s = Scratch::in_folder(b"caf\xe9");
    let put = |name: &[u8], text: &str| {
        std::fs::write(s.path().join(fs_path(name)), text).expect("write");
    };
    put(b"caf\xe9.txt", "one\n");
    s.commit_all("init");
    put(b"caf\xe9.txt", "two\n");
    put(b"\xfe.txt", "a\n");
    put(b"\xff.txt", "b\n");
    let git_z = |args: &[&str]| -> Vec<Vec<u8>> {
        let out = std::process::Command::new("git")
            .current_dir(s.path())
            .args(args)
            .output()
            .expect("run git");
        let mut v: Vec<Vec<u8>> = out.stdout.split(|&b| b == 0).map(<[u8]>::to_vec).collect();
        v.retain(|f| !f.is_empty());
        v
    };

    let mut ui = Ui::open(&s);
    ui.wait_loaded(1);
    assert!(ui.screen().contains("caf\u{fffd}.txt"), "{}", ui.screen());
    menu_on_row(
        &mut ui,
        |ui, r| matches!(r, Row::File { sec, file } if ui.app.section_files(*sec)[*file].path() == b"\xff.txt".as_slice()),
        ' ',
    );
    ui.settle();
    assert_eq!(
        git_z(&["diff", "--cached", "--name-only", "-z"]),
        [b"\xff.txt"]
    );

    ui.wait("the staged file", |u| {
        u.screen().contains("Staged changes (1)")
    });
    ui.key(KeyCode::Char('3'));
    ask_to_discard(
        &mut ui,
        |ui, r| matches!(r, Row::File { sec: Section::Unstaged, file } if ui.app.section_files(Section::Unstaged)[*file].path() == b"caf\xe9.txt".as_slice()),
    );
    assert!(
        ui.screen()
            .contains("unstaged changes to caf\u{fffd}.txt will be"),
        "{}",
        ui.screen()
    );
    ui.key(KeyCode::Char('y'));
    ui.settle();
    assert_eq!(
        std::fs::read(s.path().join(fs_path(b"caf\xe9.txt"))).expect("read"),
        b"one\n"
    );
    assert_eq!(git_z(&["ls-files", "-o", "-z"]), [b"\xfe.txt"]);
}

#[test]
fn right_click_on_a_commit_opens_its_menu() {
    let s = repo_with_change();
    let mut ui = Ui::open(&s);
    ui.wait_loaded(2);
    // Row 1 is the newest commit. Row 0 is the working directory.
    let r = ui.find_hit(|t| matches!(t, Target::HistoryRow(1)));
    ui.click(MouseButton::Right, r);
    assert!(matches!(ui.app.overlays.last(), Some(Overlay::Menu(_))));
    let screen = ui.screen();
    assert!(screen.contains("Reword"), "{screen}");
    assert!(screen.contains("Squash into parent"), "{screen}");
    // Clicking outside a menu closes it.
    ui.click(MouseButton::Left, Rect::new(0, 35, 1, 1));
    assert!(ui.app.overlays.is_empty());
}

#[test]
fn clicks_behind_a_dialog_are_ignored() {
    let s = repo_with_change();
    let mut ui = Ui::open(&s);
    ui.wait_loaded(2);
    let help = ui.find_hit(|t| matches!(t, Target::Button(Cmd::Help)));

    // A click outside a menu only closes the menu.
    ui.git('F');
    ui.settle();
    ui.key(KeyCode::Char('?'));
    assert!(matches!(ui.app.overlays.last(), Some(Overlay::Menu(_))));
    ui.click(MouseButton::Left, help);
    assert!(ui.app.overlays.is_empty());

    // A click outside a dialog does nothing at all.
    ui.git('S');
    assert!(matches!(ui.app.overlays.last(), Some(Overlay::Input(_))));
    ui.click(MouseButton::Left, help);
    assert_eq!(ui.app.overlays.len(), 1);
}

#[test]
fn menus_from_the_keyboard_open_in_the_middle() {
    let s = repo_with_change();
    let mut ui = Ui::open(&s);
    ui.wait_loaded(2);
    let anchor = |u: &Ui| match u.app.overlays.last() {
        Some(Overlay::Menu(m)) => m.anchor,
        _ => panic!("no menu is open"),
    };

    // `,` opens the git menu in the middle, and so does its push key.
    ui.mouse(MouseEventKind::Moved, 3, 3);
    ui.key(KeyCode::Char(','));
    assert_eq!(anchor(&ui), None);
    ui.key(KeyCode::Char('P'));
    assert_eq!(ui.app.overlays.len(), 1);
    assert_eq!(anchor(&ui), None);
    ui.key(KeyCode::Esc);
    assert!(ui.app.overlays.is_empty());

    // Clicking the push item opens the push menu at the pointer.
    ui.key(KeyCode::Char(','));
    let push = ui.find_hit(|t| matches!(t, Target::MenuItem(i) if matches!(ui.app.overlays.last(), Some(Overlay::Menu(m)) if m.items[*i].cmd == Cmd::PushMenu)));
    ui.click(MouseButton::Left, push);
    assert_eq!(anchor(&ui), Some((push.x, push.y)));
    ui.key(KeyCode::Esc);

    // Keys in the help menu don't run anything, because the same key can
    // mean something else after `.` or `,`.
    ui.key(KeyCode::Char('?'));
    ui.key(KeyCode::Char('P'));
    assert_eq!(ui.app.overlays.len(), 1);
    assert!(
        matches!(ui.app.overlays.last(), Some(Overlay::Menu(m)) if m.help),
        "{}",
        ui.screen()
    );
    ui.key(KeyCode::Esc);

    // The context menu key is the exception. Its menu opens next to the
    // selected row, because that's what it acts on.
    ui.key(KeyCode::Char('.'));
    assert!(anchor(&ui).is_some());
}

/// Ids in a SHA-256 repository are longer, but everything else works the
/// same.
#[test]
fn opens_a_sha256_repository() {
    let s = Scratch::sha256();
    write_change(&s);
    let mut ui = Ui::open(&s);
    ui.wait_loaded(2);
    ui.select_commit(1);
    let commit = ui.app.detail.commit.clone().expect("commit");
    assert_eq!(commit.id.as_bytes().len(), 32);
    assert_eq!(commit.message, "Add a fourth note\n");
    let files: Vec<String> = commit.files.iter().map(|f| f.path().to_string()).collect();
    assert_eq!(files, ["notes.txt"]);
    assert_eq!(
        commit.texts[0].new.as_deref(),
        Some("one\ntwo\nthree\nfour\n")
    );
}

#[test]
fn first_load_starts_at_the_top() {
    // An empty repository, so the detail pane has only a few rows.
    let s = Scratch::new();
    s.write("a.txt", "hi\n");
    let mut ui = Ui::open(&s);
    ui.wait_loaded(0);
    ui.key(KeyCode::Char('3'));
    // The cursor starts after the message box, on the first section.
    assert_eq!(cursor_row(&ui), Row::Section(Section::Untracked));
    ui.key(KeyCode::Char('j'));
    assert!(matches!(cursor_row(&ui), Row::File { .. }));
    ui.dot(' ');
    ui.wait("a.txt to be staged", |u| {
        u.screen().contains("Staged changes (1)")
    });
}

/// The working directory's message box is a stop for the keys in the
/// detail pane. There, `.y` and `.Y` copy its first line and all of it,
/// and `.a` and `.i` edit it from its end and its start.
#[test]
fn the_message_box_can_be_selected() {
    let s = repo_with_change();
    let mut ui = Ui::open(&s);
    ui.wait_loaded(2);
    ui.git('c');
    ui.type_text("Fix the bug");
    ui.key(KeyCode::Enter);
    ui.key(KeyCode::Enter);
    ui.type_text("Details");
    // Leaving the box selects it.
    ui.key(KeyCode::Esc);
    assert_eq!(ui.app.focus, Focus::Detail);
    assert_eq!(cursor_row(&ui), Row::MessageBox);
    assert!(ui.app.detail.on_message());
    // The doc doesn't draw the box's row, because the box is above it.
    ui.draw();
    assert_eq!(ui.app.detail.scroll, 1);
    assert!(!ui.app.hits.iter().any(|(_, t)| *t == Target::DocRow(0)));

    ui.dot('y');
    assert_eq!(ui.app.clipboard.as_deref(), Some("Fix the bug"));
    ui.dot('Y');
    assert_eq!(ui.app.clipboard.as_deref(), Some("Fix the bug\n\nDetails"));

    // j goes on to the files, and k and g come back.
    ui.key(KeyCode::Char('j'));
    assert_eq!(cursor_row(&ui), Row::Section(Section::Unstaged));
    ui.key(KeyCode::Char('k'));
    assert_eq!(cursor_row(&ui), Row::MessageBox);
    ui.key(KeyCode::Char('j'));
    ui.key(KeyCode::Char('g'));
    assert_eq!(cursor_row(&ui), Row::MessageBox);

    ui.dot('i');
    assert_eq!(ui.app.focus, Focus::Message);
    assert_eq!(ui.app.message.cursor(), (0, 0));
    ui.type_text("Really ");
    ui.key(KeyCode::Esc);
    ui.dot('a');
    assert_eq!(ui.app.focus, Focus::Message);
    ui.type_text("!");
    assert_eq!(ui.app.message.text(), "Really Fix the bug\n\nDetails!");

    // A click on the box still edits it, where the click was.
    ui.key(KeyCode::Esc);
    ui.draw();
    let r = ui.find_hit(|t| *t == Target::Message);
    ui.click(MouseButton::Left, r);
    assert_eq!(ui.app.focus, Focus::Message);
    assert_eq!(ui.app.message.cursor(), (0, 0));
}

/// The top bar warns once another terkit takes the place of the running
/// one, for as long as it's there.
#[test]
fn warns_when_terkit_was_updated() {
    let s = repo_with_change();
    let dir = tempfile::tempdir().expect("tempdir");
    let exe = dir.path().join("terkit");
    let install = |contents: &str| {
        let new = dir.path().join("new");
        std::fs::write(&new, contents).expect("write");
        std::fs::rename(&new, &exe).expect("rename");
    };
    install("old");
    let mut ui = Ui::open_with_exe(&s, &exe);
    ui.wait_loaded(2);
    let top = |ui: &Ui| ui.screen().lines().next().unwrap_or_default().to_owned();
    assert!(!top(&ui).contains("updated"), "{}", top(&ui));

    install("new");
    ui.wait("the warning", |u| u.app.updated);
    let long = "terkit was updated, restart tergi to use it";
    assert!(top(&ui).trim_end().ends_with(long), "{}", top(&ui));
    // The branch stays in view next to a shorter warning.
    ui.term = Terminal::new(TestBackend::new(80, 24)).expect("terminal");
    ui.draw();
    let short = top(&ui);
    assert!(short.trim_end().ends_with(" terkit was updated"), "{short}");
    assert!(short.contains("⎇ main"), "{short}");
    for w in 1..80 {
        ui.term = Terminal::new(TestBackend::new(w, 24)).expect("terminal");
        ui.draw();
    }
    ui.term = Terminal::new(TestBackend::new(140, 36)).expect("terminal");

    install("old");
    ui.wait("the warning to go away", |u| !u.app.updated);
    assert!(!top(&ui).contains("updated"), "{}", top(&ui));
}

/// A commit's message is selected as a whole, by the keys or by a click
/// on any of its lines. Editing it rewords the commit.
#[test]
fn a_commits_message_can_be_selected() {
    let s = Scratch::new();
    s.write("a.txt", "a\n");
    s.commit_all("Add a");
    s.write("a.txt", "b\n");
    s.commit_all("Change a\n\nIt said a.");
    let dir = tempfile::tempdir().expect("tempdir");
    let config = dir.path().join("tergi").join("config.toml");
    let mut ui = Ui::open_with_config(&s, Some(&config));
    ui.wait_loaded(2);
    ui.palette("use vim keys");
    assert!(ui.app.cfg.vim_keys);
    ui.select_commit(1);
    ui.key(KeyCode::Char('3'));
    assert_eq!(ui.app.detail.cursor, 0);
    assert!(ui.app.detail.on_message());
    assert_eq!(ui.app.detail.message_rows, 0..3);

    ui.dot('y');
    assert_eq!(ui.app.clipboard.as_deref(), Some("Change a"));
    ui.dot('Y');
    assert_eq!(ui.app.clipboard.as_deref(), Some("Change a\n\nIt said a."));

    // A click on the body selects the whole message.
    ui.key(KeyCode::Char('j'));
    assert!(!ui.app.detail.on_message());
    ui.draw();
    let body = ui.doc_row(|r| *r == Row::Meta(2));
    ui.click(MouseButton::Left, body);
    assert_eq!(ui.app.detail.cursor, 0);
    assert!(ui.app.detail.on_message());
    ui.draw();
    let sel = ui.app.theme.sel_unfocused;
    let bg = |ui: &Ui, r: Rect| ui.term.backend().buffer()[(r.x + 1, r.y)].bg;
    assert_eq!(bg(&ui, body), sel);

    // `.i` rewords from the start, in insert mode.
    ui.dot('i');
    ui.wait("the message editor", |u| u.app.edit.is_some());
    let text = &ui.app.edit.as_ref().expect("the editor").input.text;
    assert_eq!(text.cursor(), (0, 0));
    assert_eq!(ui.app.vim_mode(), Some(Mode::Insert));
    ui.type_text("Really ");
    ui.key_with(KeyCode::Enter, KeyModifiers::CONTROL);
    ui.wait("the reword", |u| {
        u.app.busy.is_none()
            && u.app
                .history
                .commits
                .first()
                .is_some_and(|c| c.summary == "Really Change a")
    });

    // `.a` rewords from the end.
    ui.app.select_history(1);
    ui.wait("the new commit", |u| {
        u.app
            .detail
            .commit
            .as_ref()
            .is_some_and(|c| c.message.starts_with("Really"))
    });
    ui.key(KeyCode::Char('3'));
    ui.dot('a');
    ui.wait("the message editor", |u| u.app.edit.is_some());
    assert_eq!(ui.app.vim_mode(), Some(Mode::Insert));
    ui.type_text(" Now it says b.");
    ui.key_with(KeyCode::Enter, KeyModifiers::CONTROL);
    ui.wait("the reword", |u| {
        u.app.busy.is_none() && s.sh(&["log", "-1", "--format=%B"]).contains("b.")
    });
    assert_eq!(
        s.sh(&["log", "-1", "--format=%B"]).trim_end(),
        "Really Change a\n\nIt said a. Now it says b."
    );
}

#[test]
fn buttons_under_a_dialog_do_not_light_up() {
    let s = repo_with_change();
    let mut ui = Ui::open(&s);
    ui.wait_loaded(2);
    let hint = ui.find_hit(|t| matches!(t, Target::Button(Cmd::Help)));
    let bg = |u: &Ui| u.term.backend().buffer()[(hint.x, hint.y)].bg;
    let normal = bg(&ui);

    // Hovering a hint normally changes its color.
    ui.mouse(MouseEventKind::Moved, hint.x, hint.y);
    assert_ne!(bg(&ui), normal);

    // With a dialog open, it stays as it was.
    ui.mouse(MouseEventKind::Moved, 0, 20);
    ui.git('S');
    ui.mouse(MouseEventKind::Moved, hint.x, hint.y);
    assert_eq!(bg(&ui), normal);
}

#[test]
fn clickable_rows_in_the_detail_pane_light_up() {
    let s = repo_with_change();
    let mut ui = Ui::open(&s);
    ui.wait_loaded(2);
    ui.select_commit(1);
    ui.draw();
    let away = ui.find_hit(|t| matches!(t, Target::Button(Cmd::Help)));
    let meta = |u: &Ui, click: bool| {
        u.doc_row(|r| matches!(r, Row::Meta(m) if u.app.detail.meta[*m].click.is_some() == click))
    };
    let lights_up = |u: &mut Ui, r: Rect| {
        let at = (r.right() - 2, r.y);
        u.mouse(MouseEventKind::Moved, away.x, away.y);
        let normal = u.term.backend().buffer()[at].bg;
        u.mouse(MouseEventKind::Moved, r.x + 1, r.y);
        u.term.backend().buffer()[at].bg != normal
    };

    let file = ui.doc_row(|r| matches!(r, Row::File { .. }));
    assert!(lights_up(&mut ui, file), "{}", ui.screen());
    // Hunk headers and bottom edges can be dragged.
    let hunk = ui.doc_row(|r| matches!(r, Row::Hunk { .. }));
    assert!(lights_up(&mut ui, hunk), "{}", ui.screen());
    let end = ui.doc_row(|r| matches!(r, Row::HunkEnd { .. }));
    let edge = |u: &Ui| u.term.backend().buffer()[(end.x + 1, end.y)].fg;
    ui.mouse(MouseEventKind::Moved, away.x, away.y);
    let normal = edge(&ui);
    ui.mouse(MouseEventKind::Moved, end.x + 1, end.y);
    assert_ne!(edge(&ui), normal, "{}", ui.screen());
    let parent = meta(&ui, true);
    assert!(lights_up(&mut ui, parent), "{}", ui.screen());
    // Clicking the subject does nothing, so it stays as it was.
    let subject = meta(&ui, false);
    assert!(!lights_up(&mut ui, subject), "{}", ui.screen());
}

#[test]
fn right_click_selects_without_activating() {
    let s = repo_with_change();
    let mut ui = Ui::open(&s);
    ui.wait_loaded(2);
    let hunks = |u: &Ui| {
        u.app
            .detail
            .rows
            .iter()
            .filter(|r| matches!(r, Row::Hunk { .. }))
            .count()
    };
    assert_eq!(hunks(&ui), 1);

    // On a file header, the menu opens and the file stays unfolded.
    let file = ui.doc_row(|r| matches!(r, Row::File { .. }));
    ui.click(MouseButton::Right, file);
    assert!(matches!(ui.app.overlays.last(), Some(Overlay::Menu(_))));
    assert_eq!(hunks(&ui), 1);
    ui.key(KeyCode::Esc);

    // Hints in the bottom bar only react to the left button.
    let help = ui.find_hit(|t| matches!(t, Target::Button(Cmd::Help)));
    ui.click(MouseButton::Right, help);
    assert!(ui.app.overlays.is_empty());

    // A right-click outside a dialog leaves it open, like a left-click.
    ui.git('S');
    ui.click(MouseButton::Right, Rect::new(0, 35, 1, 1));
    assert!(matches!(ui.app.overlays.last(), Some(Overlay::Input(_))));
}

#[test]
fn right_click_in_the_planner_opens_one_menu() {
    let s = repo_with_change();
    let mut ui = Ui::open(&s);
    ui.wait_loaded(2);
    // Plan from the oldest commit, so there are two rows.
    ui.app.select_history(2);
    ui.key(KeyCode::Char('2'));
    ui.dot('i');
    ui.wait("the planner", |u| u.app.planner.is_some());
    let action = ui.find_hit(|t| matches!(t, Target::PlannerAction(1)));
    ui.click(MouseButton::Right, action);
    assert_eq!(ui.app.overlays.len(), 1);
    assert_eq!(ui.app.planner.as_ref().map(|p| p.selected), Some(1));
}

/// The top menu.
fn top_menu(ui: &Ui) -> &Menu {
    match ui.app.overlays.last() {
        Some(Overlay::Menu(m)) => m,
        _ => panic!("no menu is open\n{}", ui.screen()),
    }
}

fn menu_labels(ui: &Ui) -> Vec<&str> {
    top_menu(ui)
        .items
        .iter()
        .map(|a| a.label.as_str())
        .collect()
}

/// Two commits, so that only the newer one is a branch's head.
fn two_commits() -> Scratch {
    let s = Scratch::new();
    s.write("a.txt", "a\n");
    s.commit_all("First");
    s.write("a.txt", "b\n");
    s.commit_all("Second");
    s
}

#[test]
fn a_branch_at_a_commit_has_a_submenu() {
    let s = two_commits();
    let mut ui = Ui::open(&s);
    ui.wait_loaded(2);
    ui.select_commit(2);
    ui.key(KeyCode::Char('.'));
    assert!(!menu_labels(&ui).iter().any(|l| l.contains("ranch main")));
    ui.key(KeyCode::Esc);

    ui.select_commit(1);
    ui.key(KeyCode::Char('.'));
    assert!(menu_labels(&ui).contains(&"Branch main"));
    assert!(ui.screen().contains("B ▸"));
    ui.key(KeyCode::Char('B'));
    // The submenu opens on top of the menu, which stays open.
    assert_eq!(ui.app.overlays.len(), 2);
    assert!(top_menu(&ui).submenu);
    assert_eq!(top_menu(&ui).title.as_deref(), Some("main"));
    assert!(menu_labels(&ui).contains(&"Rename…"));
    // Esc and h go back to the menu, and l opens the submenu again.
    ui.key(KeyCode::Esc);
    assert_eq!(ui.app.overlays.len(), 1);
    ui.key(KeyCode::Char('l'));
    assert_eq!(ui.app.overlays.len(), 2);
    ui.key(KeyCode::Char('h'));
    assert_eq!(ui.app.overlays.len(), 1);
    ui.key(KeyCode::Right);
    assert_eq!(ui.app.overlays.len(), 2);
    // Choosing an action closes both menus.
    ui.key(KeyCode::Char('m'));
    assert_eq!(ui.app.overlays.len(), 1);
    assert!(matches!(ui.app.overlays.last(), Some(Overlay::Input(_))));
}

#[test]
fn several_branches_at_a_commit_have_a_submenu_each() {
    let s = two_commits();
    s.sh(&["branch", "feature"]);
    s.sh(&["update-ref", "refs/remotes/origin/main", "HEAD"]);
    let mut ui = Ui::open(&s);
    ui.wait_loaded(2);
    ui.wait("the refs", |u| u.app.refs.remote_branches.len() == 1);
    ui.select_commit(1);

    ui.key(KeyCode::Char('.'));
    ui.key(KeyCode::Char('B'));
    assert_eq!(top_menu(&ui).title.as_deref(), Some("Branches"));
    assert_eq!(menu_labels(&ui), ["feature", "main", "origin/main"]);
    ui.key(KeyCode::Char('3'));
    assert_eq!(ui.app.overlays.len(), 3);
    assert_eq!(top_menu(&ui).title.as_deref(), Some("origin/main"));
    assert!(menu_labels(&ui).contains(&"Delete on remote"));
    ui.key(KeyCode::Esc);
    ui.key(KeyCode::Esc);
    ui.key(KeyCode::Esc);
    assert!(ui.app.overlays.is_empty());

    // With the mouse, each submenu opens beside the item that opened it.
    let row = ui.find_hit(|t| *t == Target::HistoryRow(1));
    ui.click(MouseButton::Right, row);
    let click_item = |ui: &mut Ui, label: &str| {
        let i = menu_labels(ui)
            .iter()
            .position(|l| *l == label)
            .expect("the item");
        let r = ui.find_hit(|t| *t == Target::MenuItem(i));
        ui.click(MouseButton::Left, r);
        r
    };
    let item = click_item(&mut ui, "Branches");
    assert_eq!(ui.app.overlays.len(), 2);
    let sub = top_menu(&ui).area;
    assert!(sub.x == item.right() + 1 || sub.right() == item.x - 1);
    assert_eq!(sub.y + 1, item.y);
    click_item(&mut ui, "main");
    assert_eq!(ui.app.overlays.len(), 3);
    assert_eq!(top_menu(&ui).title.as_deref(), Some("main"));
    // A click on the first menu closes the submenus, and chooses the item
    // it is on.
    let Some(Overlay::Menu(root)) = ui.app.overlays.first() else {
        panic!("no menu");
    };
    let (x, y) = (root.area.x + 2, item.y);
    ui.click(MouseButton::Left, Rect::new(x, y, 1, 1));
    assert_eq!(ui.app.overlays.len(), 2);
    assert_eq!(top_menu(&ui).title.as_deref(), Some("Branches"));
    // A click outside all of them closes them all.
    ui.click(MouseButton::Left, Rect::new(0, 35, 1, 1));
    assert!(ui.app.overlays.is_empty());

    // An action in a submenu runs.
    ui.key(KeyCode::Char('.'));
    ui.key(KeyCode::Char('B'));
    ui.key(KeyCode::Char('1'));
    ui.key(KeyCode::Char(' '));
    assert!(ui.app.overlays.is_empty());
    ui.wait("feature to be checked out", |u| {
        u.app
            .refs
            .head_branch
            .as_ref()
            .is_some_and(|b| b == "feature")
    });
}

#[test]
fn tags_at_a_commit_have_submenus() {
    let s = two_commits();
    s.sh(&["tag", "v0", "HEAD~"]);
    s.sh(&["tag", "v1"]);
    s.sh(&["tag", "-a", "v2", "-m", "Second"]);
    let mut ui = Ui::open(&s);
    ui.wait_loaded(2);
    ui.wait("the tags", |u| u.app.refs.tags.len() == 3);

    ui.select_commit(2);
    ui.key(KeyCode::Char('.'));
    assert!(menu_labels(&ui).contains(&"Tag v0"));
    ui.key(KeyCode::Char('T'));
    assert_eq!(ui.app.overlays.len(), 2);
    assert_eq!(top_menu(&ui).title.as_deref(), Some("v0"));
    assert!(menu_labels(&ui).contains(&"Push tag"));
    ui.key(KeyCode::Esc);
    ui.key(KeyCode::Esc);

    // An annotated tag counts as being at the commit it points at.
    ui.select_commit(1);
    ui.key(KeyCode::Char('.'));
    ui.key(KeyCode::Char('T'));
    assert_eq!(top_menu(&ui).title.as_deref(), Some("Tags"));
    assert_eq!(menu_labels(&ui), ["v1", "v2"]);
    ui.key(KeyCode::Char('2'));
    assert_eq!(top_menu(&ui).title.as_deref(), Some("v2"));
    // Deleting asks first, in place of all three menus.
    ui.key(KeyCode::Char('d'));
    assert_eq!(ui.app.overlays.len(), 1);
    assert!(matches!(
        ui.app.overlays.last(),
        Some(Overlay::Confirm { .. })
    ));
}

/// What a command does, for the actions that more than one menu offers.
fn action_kind(cmd: &Cmd) -> Option<&'static str> {
    Some(match cmd {
        Cmd::CheckoutCommit(_) | Cmd::Checkout(_) | Cmd::CheckoutRemote(..) => "check out",
        Cmd::NewBranch(_) => "new branch",
        Cmd::RebaseOnto(_) => "rebase onto",
        Cmd::Merge(_) => "merge",
        _ => return None,
    })
}

/// Go through the menu `items`, titled `title`, and its submenus. Check
/// that no two enabled items of one menu have the same key, and record
/// the key of each item that `action_kind` knows, with the menu it is in.
fn walk_menu(title: &str, items: &[ActionDef], keys: &mut Vec<(&str, Option<String>, String)>) {
    let mut seen = HashSet::new();
    for a in items {
        if a.enabled
            && let Some(k) = a.key
        {
            assert!(
                seen.insert(k.label()),
                "two items on {} in {title}",
                k.label()
            );
        }
        if let Some(kind) = action_kind(&a.cmd) {
            keys.push((kind, a.key.map(|k| k.label()), title.to_string()));
        }
        if let Cmd::Submenu { title, items } = &a.cmd {
            walk_menu(title, items, keys);
        }
    }
}

#[test]
fn an_action_has_the_same_key_in_every_menu() {
    let s = two_commits();
    s.sh(&["branch", "feature", "HEAD~"]);
    s.sh(&["update-ref", "refs/remotes/origin/feature", "HEAD~"]);
    s.sh(&["tag", "v1", "HEAD~"]);
    let mut ui = Ui::open(&s);
    ui.wait_loaded(2);
    ui.wait("the refs", |u| {
        u.app.refs.remote_branches.len() == 1 && u.app.refs.tags.len() == 1
    });

    // The commit's menu and the menus of the branches and the tag at it.
    ui.select_commit(2);
    let menu: Vec<ActionDef> = ui
        .app
        .actions(Context::History)
        .into_iter()
        .filter(|a| a.menu)
        .collect();
    let mut keys = Vec::new();
    walk_menu("the commit's menu", &menu, &mut keys);
    for (kind, menus) in [
        ("check out", 3),
        ("new branch", 4),
        ("rebase onto", 3),
        ("merge", 2),
    ] {
        let found: Vec<_> = keys.iter().filter(|(k, ..)| *k == kind).collect();
        assert_eq!(found.len(), menus, "{kind}: {found:?}");
        let (_, first, _) = found[0];
        assert!(first.is_some(), "{kind}: {found:?}");
        for (_, key, title) in &found {
            assert_eq!(key, first, "{kind} in {title}: {found:?}");
        }
    }

    // The working directory's menu and the git menu.
    ui.app.select_history(0);
    let git = ui.app.repo_actions();
    let mut shared = 0;
    for a in ui
        .app
        .actions(Context::History)
        .into_iter()
        .filter(|a| a.menu)
    {
        if let Some(g) = git.iter().find(|g| g.cmd == a.cmd) {
            assert_eq!(a.key, g.key, "{}", a.label);
            shared += 1;
        }
    }
    assert!(shared > 0);
}

#[test]
fn space_in_the_menu_checks_out_a_commit() {
    let s = two_commits();
    let first = s.sh(&["rev-parse", "HEAD~"]);
    let mut ui = Ui::open(&s);
    ui.wait_loaded(2);
    ui.select_commit(2);
    ui.dot(' ');
    ui.settle();
    assert!(ui.app.overlays.is_empty(), "{}", ui.screen());
    // It checks out the commit, rather than selecting it as Space does by
    // itself.
    assert!(ui.app.history.marked().is_none());
    assert_eq!(s.sh(&["rev-parse", "HEAD"]), first);
    ui.wait("the detached HEAD", |u| u.app.refs.head_branch.is_none());
}

#[test]
fn folds_do_not_carry_over_to_other_commits() {
    let s = Scratch::new();
    s.write("big.txt", "start\n");
    s.commit_all("Start");
    let many: String = (0..500).map(|i| format!("line {i}\n")).collect();
    s.write("big.txt", &many);
    s.commit_all("Add a lot");
    s.write("big.txt", &many.replace("line 7\n", "line seven\n"));
    s.commit_all("Change one line");
    let mut ui = Ui::open(&s);
    ui.wait_loaded(3);
    let hunks = |u: &Ui| {
        u.app
            .detail
            .rows
            .iter()
            .filter(|r| matches!(r, Row::Hunk { .. }))
            .count()
    };

    // A long diff isn't folded until the user folds it.
    ui.select_commit(2);
    assert_eq!(hunks(&ui), 1);
    ui.key(KeyCode::Char('3'));
    ui.key(KeyCode::Char('Z'));
    assert_eq!(hunks(&ui), 0);
    // The diff of the same file in another commit isn't folded.
    ui.select_commit(1);
    assert_eq!(hunks(&ui), 1);
}

/// Fold or unfold a file in the detail pane, as Space does on its row.
fn toggle_fold(ui: &mut Ui, sec: Section, path: &str) {
    let app = &ui.app;
    let i = app
        .detail
        .rows
        .iter()
        .position(|r| matches!(r, Row::File { sec: s, file } if *s == sec && app.section_files(sec)[*file].path() == path))
        .expect("the file's row");
    ui.app.detail.cursor = i;
    ui.run_cmd(Cmd::ToggleFold);
}

fn folded(ui: &Ui, sec: Section, path: &str) -> bool {
    ui.app
        .detail
        .collapsed
        .contains(&(sec, BString::from(path)))
}

/// The folded files in the working directory, in order.
fn workdir_folds(ui: &Ui) -> Vec<(Section, BString)> {
    let mut folds: Vec<_> = ui
        .app
        .detail
        .collapsed
        .iter()
        .filter(|(sec, _)| *sec != Section::Commit)
        .cloned()
        .collect();
    folds.sort();
    folds
}

#[test]
fn folds_are_saved_for_each_commit_and_section() {
    let s = Scratch::new();
    s.write("a.txt", "a\n");
    s.write("b.txt", "b\n");
    s.commit_all("Add a and b");
    s.write("a.txt", "a2\n");
    s.write("b.txt", "b2\n");
    s.commit_all("Change a and b");
    s.write("a.txt", "a3\n");
    s.write("c.txt", "c\n");
    s.sh(&["add", "c.txt"]);
    let dir = tempfile::tempdir().expect("tempdir");
    let store = dir.path().join("state.redb");
    let mut ui = Ui::open_with_store(&s, &store);
    ui.wait_loaded(2);

    // Each commit has its own folds.
    ui.select_commit(1);
    toggle_fold(&mut ui, Section::Commit, "a.txt");
    ui.select_commit(2);
    assert!(!folded(&ui, Section::Commit, "a.txt"));
    toggle_fold(&mut ui, Section::Commit, "b.txt");
    ui.select_commit(1);
    assert!(folded(&ui, Section::Commit, "a.txt"));
    assert!(!folded(&ui, Section::Commit, "b.txt"));

    ui.app.select_history(0);
    toggle_fold(&mut ui, Section::Unstaged, "a.txt");
    toggle_fold(&mut ui, Section::Staged, "c.txt");
    let want = |folds: &[(Section, &str)]| -> Vec<(Section, BString)> {
        folds
            .iter()
            .map(|(sec, p)| (*sec, BString::from(*p)))
            .collect()
    };

    // The next run reads them back.
    ui.finish_saving();
    drop(ui);
    let mut ui = Ui::open_with_store(&s, &store);
    ui.wait_loaded(2);
    assert_eq!(
        workdir_folds(&ui),
        want(&[(Section::Unstaged, "a.txt"), (Section::Staged, "c.txt")])
    );
    ui.select_commit(1);
    assert!(folded(&ui, Section::Commit, "a.txt"));
    assert!(!folded(&ui, Section::Commit, "b.txt"));
    ui.select_commit(2);
    assert!(folded(&ui, Section::Commit, "b.txt"));
    assert!(!folded(&ui, Section::Commit, "a.txt"));

    // A file that is staged or unstaged as a whole takes its fold along.
    ui.app.select_history(0);
    ui.run_cmd(Cmd::Stage(Unit::File(Section::Unstaged, "a.txt".into())));
    ui.settle();
    let staged = want(&[(Section::Staged, "a.txt"), (Section::Staged, "c.txt")]);
    ui.wait("a.txt to be staged and folded", |u| {
        workdir_folds(u) == staged
    });
    ui.run_cmd(Cmd::Unstage(Unit::File(Section::Staged, "c.txt".into())));
    ui.settle();
    let untracked = want(&[(Section::Untracked, "c.txt"), (Section::Staged, "a.txt")]);
    ui.wait("c.txt to be untracked and folded", |u| {
        workdir_folds(u) == untracked
    });
    ui.run_cmd(Cmd::StageAll);
    ui.settle();
    ui.wait("c.txt to be staged and folded", |u| {
        workdir_folds(u) == staged
    });

    ui.finish_saving();
    drop(ui);
    let mut ui = Ui::open_with_store(&s, &store);
    // This is what the store has, before the working directory loads.
    assert_eq!(workdir_folds(&ui), staged);
    ui.wait_loaded(2);

    // Once a file's change is gone, so is its fold.
    s.sh(&["commit", "-m", "Commit a and c"]);
    ui.run_cmd(Cmd::Refresh);
    ui.wait("the folds to go", |u| workdir_folds(u).is_empty());
    ui.finish_saving();
    drop(ui);
    let ui = Ui::open_with_store(&s, &store);
    assert_eq!(workdir_folds(&ui), []);
}

#[test]
fn a_large_commit_remembers_the_files_unfolded_in_it() {
    let s = Scratch::new();
    for i in 0..41 {
        s.write(&format!("f{i:02}.txt"), "x\n");
    }
    s.commit_all("Add many files");
    s.write("other.txt", "y\n");
    s.commit_all("Add another file");
    let dir = tempfile::tempdir().expect("tempdir");
    let store = dir.path().join("state.redb");
    let mut ui = Ui::open_with_store(&s, &store);
    ui.wait_loaded(2);
    let commit_folds = |u: &Ui| {
        u.app
            .detail
            .collapsed
            .iter()
            .filter(|(sec, _)| *sec == Section::Commit)
            .count()
    };

    // A commit with more than 40 files starts with all of them folded.
    ui.select_commit(2);
    assert_eq!(commit_folds(&ui), 41);
    toggle_fold(&mut ui, Section::Commit, "f03.txt");
    ui.select_commit(1);
    assert_eq!(commit_folds(&ui), 0);
    ui.select_commit(2);
    assert_eq!(commit_folds(&ui), 40);
    assert!(!folded(&ui, Section::Commit, "f03.txt"));

    // With everything unfolded, nothing is folded the next time either.
    ui.run_cmd(Cmd::FoldAll);
    assert_eq!(commit_folds(&ui), 41);
    ui.run_cmd(Cmd::FoldAll);
    assert_eq!(commit_folds(&ui), 0);
    ui.finish_saving();
    drop(ui);
    let mut ui = Ui::open_with_store(&s, &store);
    ui.wait_loaded(2);
    ui.select_commit(2);
    assert_eq!(commit_folds(&ui), 0);
}

/// The remotes in the fetch dialog, whether each is checked, and whether
/// prune is.
fn fetch_dialog(ui: &Ui) -> (Vec<(String, bool)>, bool) {
    match ui.app.overlays.last() {
        Some(Overlay::Fetch(d)) => (
            d.remotes
                .iter()
                .map(|(r, on)| (r.to_string(), *on))
                .collect(),
            d.prune,
        ),
        _ => panic!("the fetch dialog isn't open\n{}", ui.screen()),
    }
}

fn has_ref(s: &Scratch, name: &str) -> bool {
    !s.sh(&["for-each-ref", name]).is_empty()
}

#[test]
fn fetch_asks_which_remotes_and_remembers_the_choices() {
    let s = Scratch::new();
    s.write("a.txt", "a\n");
    s.commit_all("Add a");
    let remotes = tempfile::tempdir().expect("tempdir");
    let bare = |name: &str| {
        let p = remotes.path().join(name);
        let p = p.to_str().expect("UTF-8 temporary path").to_string();
        s.sh(&["init", "-q", "--bare", &p]);
        s.sh(&["remote", "add", name, &p]);
        s.sh(&["push", "-q", name, "HEAD:main"]);
        p
    };
    let origin = bare("origin");
    let upstream = bare("upstream");
    // A branch that the first fetch shouldn't prune and the second should.
    s.sh(&["push", "-q", "origin", "HEAD:gone"]);
    s.sh(&["--git-dir", &origin, "branch", "-D", "gone"]);
    s.sh(&["--git-dir", &origin, "branch", "o-new", "main"]);
    s.sh(&["--git-dir", &upstream, "branch", "u-new", "main"]);
    let dir = tempfile::tempdir().expect("tempdir");
    let store = dir.path().join("state.redb");
    let mut ui = Ui::open_with_store(&s, &store);
    ui.wait_loaded(1);

    // At first every remote is checked, and so is prune.
    ui.git('F');
    let all = vec![("origin".to_string(), true), ("upstream".to_string(), true)];
    assert_eq!(fetch_dialog(&ui), (all.clone(), true));
    ui.key(KeyCode::Down);
    ui.key(KeyCode::Char(' '));
    let prune = ui.find_hit(|t| *t == Target::Checkbox(2));
    ui.click(MouseButton::Left, prune);
    let origin_only = vec![
        ("origin".to_string(), true),
        ("upstream".to_string(), false),
    ];
    assert_eq!(fetch_dialog(&ui), (origin_only.clone(), false));

    // With nothing checked, the dialog stays open.
    ui.key(KeyCode::Up);
    ui.key(KeyCode::Up);
    ui.key(KeyCode::Char(' '));
    ui.key(KeyCode::Char('F'));
    assert!(ui.app.busy.is_none());
    ui.key(KeyCode::Char(' '));
    assert_eq!(fetch_dialog(&ui), (origin_only.clone(), false));

    ui.key(KeyCode::Char('F'));
    assert!(ui.app.overlays.is_empty(), "{}", ui.screen());
    ui.settle();
    assert!(has_ref(&s, "refs/remotes/origin/o-new"));
    assert!(!has_ref(&s, "refs/remotes/upstream/u-new"));
    assert!(has_ref(&s, "refs/remotes/origin/gone"));

    // The next run starts with the same choices. Cancelling forgets what
    // changed in the dialog.
    ui.finish_saving();
    drop(ui);
    let mut ui = Ui::open_with_store(&s, &store);
    ui.wait_loaded(1);
    ui.git('F');
    assert_eq!(fetch_dialog(&ui), (origin_only.clone(), false));
    ui.key(KeyCode::Char(' '));
    ui.key(KeyCode::Esc);
    assert!(ui.app.overlays.is_empty());
    ui.git('F');
    assert_eq!(fetch_dialog(&ui), (origin_only, false));

    // Check everything again, and fetch with the button.
    ui.key(KeyCode::Down);
    ui.key(KeyCode::Char(' '));
    ui.key(KeyCode::Down);
    ui.key(KeyCode::Char(' '));
    let fetch = ui.find_hit(|t| *t == Target::Button(Cmd::SubmitInput));
    ui.click(MouseButton::Left, fetch);
    assert!(ui.app.overlays.is_empty(), "{}", ui.screen());
    ui.settle();
    assert!(has_ref(&s, "refs/remotes/upstream/u-new"));
    assert!(!has_ref(&s, "refs/remotes/origin/gone"));
    ui.finish_saving();
    drop(ui);
    let mut ui = Ui::open_with_store(&s, &store);
    ui.wait_loaded(1);
    ui.git('F');
    assert_eq!(fetch_dialog(&ui), (all, true));
}

/// Select a remote in the sidebar and press `.F` on it.
fn fetch_from_sidebar(ui: &mut Ui, remote: &str) {
    ui.app.sidebar_visible = Some(true);
    ui.run_cmd(Cmd::Focus(Focus::Sidebar));
    ui.draw();
    let i = ui
        .app
        .sidebar
        .rows
        .iter()
        .position(|r| *r == SideRow::Remote(remote.into()))
        .expect("a row for the remote");
    ui.app.sidebar_select(i);
    ui.dot('F');
}

#[test]
fn fetch_from_the_sidebar_asks_only_about_prune() {
    let s = Scratch::new();
    s.write("a.txt", "a\n");
    s.commit_all("Add a");
    let remotes = tempfile::tempdir().expect("tempdir");
    let mut upstream = String::new();
    for name in ["origin", "upstream"] {
        let p = remotes.path().join(name);
        let p = p.to_str().expect("UTF-8 temporary path").to_string();
        s.sh(&["init", "-q", "--bare", &p]);
        s.sh(&["remote", "add", name, &p]);
        s.sh(&["push", "-q", name, "HEAD:main"]);
        s.sh(&["--git-dir", &p, "branch", "new", "main"]);
        upstream = p;
    }
    s.sh(&["push", "-q", "upstream", "HEAD:gone"]);
    let dir = tempfile::tempdir().expect("tempdir");
    let store = dir.path().join("state.redb");
    let mut ui = Ui::open_with_store(&s, &store);
    ui.wait_loaded(1);

    // Leave origin out of the fetch from the git menu.
    ui.git('F');
    ui.key(KeyCode::Char(' '));
    ui.key(KeyCode::Char('F'));
    ui.settle();
    assert!(!has_ref(&s, "refs/remotes/origin/new"));
    s.sh(&["--git-dir", &upstream, "branch", "-D", "gone"]);

    // The dialog for one remote only has the prune box, which starts as
    // the last fetch left it.
    fetch_from_sidebar(&mut ui, "upstream");
    assert_eq!(fetch_dialog(&ui), (vec![], true));
    assert!(
        ui.screen().contains("Fetch from upstream"),
        "{}",
        ui.screen()
    );
    ui.key(KeyCode::Char(' '));
    ui.key(KeyCode::Char('F'));
    assert!(ui.app.overlays.is_empty(), "{}", ui.screen());
    ui.settle();
    assert!(has_ref(&s, "refs/remotes/upstream/new"));
    assert!(has_ref(&s, "refs/remotes/upstream/gone"));
    assert!(!has_ref(&s, "refs/remotes/origin/new"));

    // Its prune choice is the git menu's too, and the remotes the git
    // menu left out stay out.
    let origin_out = vec![
        ("origin".to_string(), false),
        ("upstream".to_string(), true),
    ];
    ui.git('F');
    assert_eq!(fetch_dialog(&ui), (origin_out.clone(), false));
    ui.key(KeyCode::Esc);

    ui.finish_saving();
    drop(ui);
    let mut ui = Ui::open_with_store(&s, &store);
    ui.wait_loaded(1);
    fetch_from_sidebar(&mut ui, "upstream");
    assert_eq!(fetch_dialog(&ui), (vec![], false));
    ui.key(KeyCode::Char(' '));
    ui.key(KeyCode::Enter);
    ui.settle();
    assert!(!has_ref(&s, "refs/remotes/upstream/gone"));
    ui.git('F');
    assert_eq!(fetch_dialog(&ui), (origin_out, true));
}

/// Code blocks in a message keep their lines, which scroll sideways.
#[test]
fn long_message_lines_scroll_sideways() {
    let s = Scratch::new();
    s.write("a.txt", "a\n");
    let long = format!("    {}the end", "word ".repeat(40));
    s.commit_all(&format!("Subject\n\n{long}"));
    let mut ui = Ui::open(&s);
    ui.wait_loaded(1);
    ui.select_commit(1);
    ui.draw();
    assert!(!ui.screen().contains("the end"), "{}", ui.screen());
    let r = ui.doc_row(|r| matches!(r, Row::Meta(_)));
    for _ in 0..200 {
        ui.mouse(MouseEventKind::ScrollRight, r.x, r.y);
    }
    assert!(ui.screen().contains("the end"), "{}", ui.screen());
}

/// Paragraphs of a message are joined and wrapped to the pane, and wrap
/// again when the pane gets narrower, with the cursor still on the
/// line it was on.
#[test]
fn message_paragraphs_wrap_to_the_text_width_or_the_pane() {
    let s = Scratch::new();
    s.write("a.txt", "a\n");
    let long = format!("{}the\nend of it\n\n- a `list` item", "word ".repeat(40));
    s.commit_all(&format!("Subject\n\n{long}\n\nSigned-off-by: A <a@b.c>"));
    let mut ui = Ui::open(&s);
    ui.wait_loaded(1);
    ui.select_commit(1);
    ui.draw();
    let screen = ui.screen();
    assert!(screen.contains("the end of it"), "{screen}");
    assert!(screen.contains("• a list item"), "{screen}");
    assert!(screen.contains("Signed-off-by: A <a@b.c>"), "{screen}");
    let rows = |ui: &Ui| {
        ui.app
            .detail
            .rows
            .iter()
            .filter(|r| matches!(r, Row::Meta(_)))
            .count()
    };
    // In a pane wider than the text width, the message wraps to the text
    // width.
    ui.term = Terminal::new(TestBackend::new(220, 36)).expect("terminal");
    ui.handle(AppEvent::Input(Event::Resize(220, 36)));
    ui.draw();
    assert!(ui.app.areas.doc.width > 100, "{:?}", ui.app.areas.doc);
    assert_eq!(ui.app.detail.wrap, 72);
    let widest = |ui: &Ui| {
        let message = ui.app.detail.meta.iter().take_while(|m| {
            !m.line
                .spans
                .iter()
                .any(|s| s.content.starts_with("Signed-off-by"))
        });
        message.map(|m| m.line.width()).max().expect("the message")
    };
    assert!((60..=72).contains(&widest(&ui)), "{}", ui.screen());
    let narrow = rows(&ui);
    // Without a text width, it wraps to the pane.
    let mut cfg = ui.app.cfg.clone();
    cfg.text_width = 0;
    ui.app.apply_config(cfg);
    ui.draw();
    assert!(widest(&ui) > 72, "{}", ui.screen());
    let wide = rows(&ui);
    assert!(wide < narrow, "{}", ui.screen());
    // Put the cursor on the commit's hash, after the message.
    let hash = ui
        .app
        .detail
        .rows
        .iter()
        .position(|r| matches!(r, Row::Meta(m) if ui_meta_text(&ui, *m).starts_with("Commit")));
    ui.app.detail.cursor = hash.expect("the commit's hash");
    ui.term = Terminal::new(TestBackend::new(90, 36)).expect("terminal");
    ui.handle(AppEvent::Input(Event::Resize(90, 36)));
    ui.draw();
    assert!(rows(&ui) > narrow, "{}", ui.screen());
    let screen = ui.screen();
    assert!(screen.contains("end of it"), "{screen}");
    let Row::Meta(m) = ui.app.detail.rows[ui.app.detail.cursor] else {
        panic!("the cursor left the header");
    };
    assert!(ui_meta_text(&ui, m).starts_with("Commit"));
}

fn ui_meta_text(ui: &Ui, m: usize) -> String {
    ui.app.detail.meta[m]
        .line
        .spans
        .iter()
        .map(|s| s.content.as_ref())
        .collect()
}

#[test]
fn each_file_scrolls_sideways_on_its_own() {
    let s = Scratch::new();
    s.write("a.txt", "a\n");
    s.write("b.txt", "b\n");
    s.commit_all("init");
    let long = |end: &str| format!("{}{end}\n", "word ".repeat(40));
    s.write("a.txt", &long("end of a"));
    s.write("b.txt", &long("end of b"));
    s.commit_all("long lines");
    let mut ui = Ui::open(&s);
    ui.wait_loaded(2);
    ui.select_commit(1);
    ui.draw();
    let r = ui.doc_row(|r| matches!(r, Row::Line { file: 0, .. }));
    for _ in 0..200 {
        ui.mouse(MouseEventKind::ScrollRight, r.x, r.y);
    }
    let screen = ui.screen();
    assert!(screen.contains("end of a"), "{screen}");
    assert!(!screen.contains("end of b"), "{screen}");
}

#[test]
fn lines_without_a_partner_are_marked_all_the_way() {
    let s = Scratch::new();
    s.write("a.txt", "gone\nkeep\nthe cat sat\n");
    s.commit_all("init");
    s.write("a.txt", "keep\nthe dog sat\nbrand new\n");
    s.commit_all("change");
    let mut ui = Ui::open(&s);
    ui.wait_loaded(2);
    ui.select_commit(1);
    ui.draw();
    let t = ui.app.theme.clone();
    // The background where `text` starts on the screen, and at the right
    // edge of the pane on that row, or of its side in the side-by-side
    // view.
    let bgs = |ui: &Ui, text: &str| {
        let buf = ui.term.backend().buffer();
        let a = ui.app.areas.doc;
        for y in a.y..a.bottom() {
            let row: String = (a.x..a.right()).map(|x| buf[(x, y)].symbol()).collect();
            if let Some(at) = row.find(text) {
                let x = a.x + row[..at].chars().count() as u16;
                let divider = a.x + a.width / 2 - 1;
                let end = if ui.app.detail.is_split() && x < divider {
                    divider
                } else {
                    a.right()
                };
                return (buf[(x, y)].bg, buf[(end - 1, y)].bg);
            }
        }
        panic!("no {text:?} on the screen");
    };
    for split in [false, true] {
        if split {
            ui.key(KeyCode::Char('t'));
        }
        assert_eq!(ui.app.detail.is_split(), split);
        // The line that was changed into another has marks on its changed
        // word only.
        assert_eq!(bgs(&ui, "the dog"), (t.add_bg, t.add_bg));
        assert_eq!(bgs(&ui, "dog"), (t.add_emph, t.add_bg));
        assert_eq!(bgs(&ui, "brand new"), (t.add_emph, t.add_bg));
        assert_eq!(bgs(&ui, "gone"), (t.del_emph, t.del_bg));
    }
}

#[test]
fn sideways_scrolling_stops_at_the_end_of_the_longest_line() {
    let s = Scratch::new();
    s.write("a.txt", "a\n");
    s.commit_all("init");
    s.write("a.txt", &format!("{}the end\nshort\n", "word ".repeat(40)));
    s.commit_all("long line");
    let mut ui = Ui::open(&s);
    ui.wait_loaded(2);
    ui.select_commit(1);
    ui.draw();
    let r = ui.doc_row(|r| matches!(r, Row::Line { file: 0, .. }));
    for _ in 0..400 {
        ui.mouse(MouseEventKind::ScrollRight, r.x, r.y);
    }
    // The end of the line is at the right edge, with the rest of the pane
    // still full of the line.
    let screen = ui.screen();
    assert!(
        screen.contains(&format!("{}the end", "word ".repeat(8))),
        "{screen}"
    );
    // Going back starts right away, without first undoing any scrolling
    // past the end.
    ui.mouse(MouseEventKind::ScrollLeft, r.x, r.y);
    let screen = ui.screen();
    assert!(!screen.contains("the end"), "{screen}");
    assert!(screen.contains("word the"), "{screen}");
}

#[test]
fn scrolling_one_way_blocks_the_other_for_a_moment() {
    let s = Scratch::new();
    s.write("a.txt", "a\n");
    s.commit_all("init");
    s.write("a.txt", &format!("{}the end\n", "word ".repeat(40)));
    s.commit_all("long line");
    let mut ui = Ui::open(&s);
    ui.wait_loaded(2);
    ui.select_commit(1);
    ui.draw();
    let r = ui.doc_row(|r| matches!(r, Row::Line { file: 0, .. }));
    // A slow machine could pause long enough between the two steps for
    // the second one to count, so try until both come in time.
    loop {
        let start = Instant::now();
        ui.mouse(MouseEventKind::ScrollDown, r.x, r.y);
        let before = ui.screen();
        ui.mouse(MouseEventKind::ScrollRight, r.x, r.y);
        if start.elapsed() < SCROLL_LOCK {
            assert_eq!(ui.screen(), before);
            break;
        }
    }
    std::thread::sleep(SCROLL_LOCK);
    let before = ui.screen();
    ui.mouse(MouseEventKind::ScrollRight, r.x, r.y);
    assert_ne!(ui.screen(), before);
}

#[test]
fn leaving_a_commit_while_it_loads_stops_loading() {
    let s = repo_with_change();
    let mut ui = Ui::open(&s);
    ui.wait_loaded(2);
    // The commit can't load before the working directory is selected
    // again, because events are only handled in `wait`.
    ui.app.select_history(1);
    assert!(ui.app.detail.loading);
    ui.app.select_history(0);
    ui.wait("the app to go idle", |u| u.app.idle());
}

#[test]
fn the_detail_pane_keeps_its_old_contents_while_a_commit_loads() {
    let s = repo_with_change();
    let mut ui = Ui::open(&s);
    ui.wait_loaded(2);
    ui.select_commit(1);
    let before = ui.term.backend().buffer().clone();
    let d = ui.app.areas.detail;
    let cells = |ui: &Ui| {
        let buf = ui.term.backend().buffer();
        d.positions().map(|p| buf[p].clone()).collect::<Vec<_>>()
    };
    let old: Vec<_> = d.positions().map(|p| before[p].clone()).collect();

    // Events are only handled in `wait`, so the other commit can't load
    // before these frames are drawn.
    ui.app.select_history(2);
    ui.draw();
    assert!(ui.app.detail.loading);
    assert_eq!(cells(&ui), old, "the pane changed during the grace period");

    ui.app.detail_wait = Instant::now().checked_sub(DETAIL_GRACE);
    ui.draw();
    let faded = cells(&ui);
    assert!(
        faded
            .iter()
            .zip(&old)
            .all(|(a, b)| a.symbol() == b.symbol())
    );
    assert!(
        faded
            .iter()
            .zip(&old)
            .any(|(a, b)| a.symbol().trim() != "" && a.fg != b.fg),
        "the old contents didn't fade"
    );

    ui.wait("the other commit to load", |u| {
        u.app.detail.commit.is_some()
    });
    assert_ne!(cells(&ui), old);
}

#[test]
fn clicks_on_detail_rows_that_are_gone_do_nothing() {
    let s = repo_with_change();
    let mut ui = Ui::open(&s);
    ui.wait_loaded(2);
    ui.select_commit(1);
    let r = ui.doc_row(|r| matches!(r, Row::Line { .. }));
    // The other commit shows a single row until it loads. Without a
    // frame in between, the clicks still find the line from before.
    ui.app.select_history(2);
    assert_eq!(ui.app.detail.rows.len(), 1);
    for button in [MouseButton::Left, MouseButton::Right] {
        for kind in [MouseEventKind::Down(button), MouseEventKind::Up(button)] {
            let ev = MouseEvent {
                kind,
                column: r.x,
                row: r.y,
                modifiers: KeyModifiers::NONE,
            };
            ui.handle(AppEvent::Input(Event::Mouse(ev)));
        }
        assert_eq!(ui.app.detail.cursor, 0);
        assert!(ui.app.overlays.is_empty());
    }
}

#[test]
fn draws_at_any_size() {
    let s = repo_with_change();
    for r in [
        "origin",
        "a-remote-with-a-name-longer-than-the-dialog-is-wide",
    ] {
        s.sh(&["remote", "add", r, "/nonexistent"]);
    }
    let mut ui = Ui::open(&s);
    ui.wait_loaded(2);
    let sizes: Vec<(u16, u16)> = [1, 2, 3, 4, 7, 12, 24, 39, 40, 70, 100, 140]
        .into_iter()
        .flat_map(|w| (1..=12).chain([24, 36]).map(move |h| (w, h)))
        .collect();
    let draw_all = |ui: &mut Ui, what: &str| {
        for &(w, h) in &sizes {
            ui.term = Terminal::new(TestBackend::new(w, h)).expect("terminal");
            let app = &mut ui.app;
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                ui.term.draw(|f| draw(app, f)).expect("draw");
            }));
            assert!(r.is_ok(), "drawing {what} at {w}x{h} panicked");
        }
        ui.term = Terminal::new(TestBackend::new(140, 36)).expect("terminal");
        ui.draw();
    };

    draw_all(&mut ui, "the working directory");
    ui.key(KeyCode::Char('t'));
    draw_all(&mut ui, "the side-by-side diff");
    ui.app.sidebar_visible = Some(true);
    ui.select_commit(1);
    draw_all(&mut ui, "a commit");

    ui.key(KeyCode::Char('?'));
    draw_all(&mut ui, "the help menu");
    ui.key(KeyCode::Esc);
    ui.key(KeyCode::Char(','));
    draw_all(&mut ui, "the git menu");
    ui.key(KeyCode::Char('S'));
    draw_all(&mut ui, "an input box");
    ui.key(KeyCode::Esc);
    ui.run_cmd(Cmd::Palette);
    draw_all(&mut ui, "the palette");
    ui.key(KeyCode::Esc);
    ui.key(KeyCode::Char('@'));
    draw_all(&mut ui, "the command log");
    ui.key(KeyCode::Esc);
    ui.run_cmd(Cmd::Drop(ui.app.history.commits[0].id));
    draw_all(&mut ui, "a confirmation");
    ui.key(KeyCode::Esc);
    ui.git('F');
    draw_all(&mut ui, "the fetch dialog");
    ui.key(KeyCode::Esc);
    ui.run_cmd(Cmd::FetchRemote("origin".into()));
    draw_all(&mut ui, "the fetch dialog for one remote");
    ui.key(KeyCode::Esc);
    ui.app.show_error(
        "Something failed",
        &anyhow::anyhow!("a long explanation\nover two lines"),
    );
    draw_all(&mut ui, "an error");
    ui.key(KeyCode::Esc);
    ui.dot('r');
    ui.wait("the message editor", |u| u.app.edit.is_some());
    draw_all(&mut ui, "the message editor");
    ui.key(KeyCode::Esc);

    ui.key(KeyCode::Char('2'));
    ui.dot('i');
    ui.wait("the planner", |u| u.app.planner.is_some());
    draw_all(&mut ui, "the planner");
}

#[test]
fn commits_and_amends_from_the_message_box() {
    let s = repo_with_change();
    let mut ui = Ui::open(&s);
    ui.wait_loaded(2);
    ui.git('a');
    ui.settle();
    ui.git('c');
    ui.type_text("#3 Use a digit");
    ui.key_with(KeyCode::Enter, KeyModifiers::CONTROL);
    // The history can show the new commit before the app hears that the
    // commit is done, which is when it empties the box.
    ui.wait("the new commit", |u| {
        u.app.history.commits.len() == 3 && u.app.message.is_empty()
    });
    assert_eq!(s.log()[0], "#3 Use a digit");
    assert!(ui.app.overlays.is_empty(), "{}", ui.screen());

    // Amend only the message.
    ui.key(KeyCode::Char('3'));
    ui.git('A');
    ui.wait("HEAD's message", |u| {
        u.app.message.text() == "#3 Use a digit"
    });
    ui.git('c');
    ui.type_text("!");
    ui.key_with(KeyCode::Char('s'), KeyModifiers::CONTROL);
    ui.settle();
    assert_eq!(
        s.log(),
        ["#3 Use a digit!", "Add a fourth note", "Add notes"]
    );
    assert!(!ui.app.amend);
    assert!(ui.app.overlays.is_empty(), "{}", ui.screen());
}

/// Install a hook that waits until there's a file `.git/go`, and then runs
/// `last`.
fn slow_hook(s: &Scratch, name: &str, last: &str) {
    use std::os::unix::fs::PermissionsExt;
    let path = format!(".git/hooks/{name}");
    s.write(
        &path,
        &format!(
            "#!/bin/sh\ni=0\nwhile [ ! -e .git/go ] && [ $i -lt 1000 ]; do sleep 0.02; i=$((i+1)); done\n{last}\n"
        ),
    );
    std::fs::set_permissions(s.file(&path), std::fs::Permissions::from_mode(0o755)).expect("chmod");
}

/// Install a `pre-commit` hook that waits until `release_commit` makes it
/// go on.
fn hold_commits(s: &Scratch) {
    slow_hook(s, "pre-commit", "");
}

/// Let the commit that the hook of `hold_commits` holds up finish.
fn release_commit(s: &Scratch, ui: &mut Ui) {
    assert!(ui.app.busy.is_some(), "{}", ui.screen());
    s.write(".git/go", "");
    ui.settle();
    assert!(ui.app.overlays.is_empty(), "{}", ui.screen());
}

#[test]
fn text_typed_while_a_commit_runs_stays() {
    let s = repo_with_change();
    hold_commits(&s);
    let mut ui = Ui::open(&s);
    ui.wait_loaded(2);
    ui.app.cfg.vim_keys = true;
    ui.git('a');
    ui.settle();
    ui.git('c');
    ui.type_text("Use a digit");
    ui.key_with(KeyCode::Enter, KeyModifiers::CONTROL);
    ui.wait("the commit", |u| u.app.busy.is_some());

    // Write the next message in place of this one.
    ui.git('c');
    ui.key(KeyCode::Esc);
    ui.type_text("ccAnd then");
    release_commit(&s, &mut ui);
    assert_eq!(s.log()[0], "Use a digit");
    assert_eq!(ui.app.message.text(), "And then");
    // The box goes on as if nothing had happened, in the same mode and
    // with the same changes to undo.
    assert_eq!(ui.app.focus, Focus::Message);
    assert_eq!(ui.app.vim_mode(), Some(Mode::Insert));
    ui.type_text(" some");
    ui.key(KeyCode::Esc);
    assert_eq!(ui.app.message.text(), "And then some");
    ui.key(KeyCode::Char('u'));
    assert_eq!(ui.app.message.text(), "Use a digit");
}

/// Text added while an amend runs stays too, but the amend is over, so
/// the next commit is a new one.
#[test]
fn an_amend_ends_when_text_was_typed_while_it_ran() {
    let s = repo_with_change();
    hold_commits(&s);
    let mut ui = Ui::open(&s);
    ui.wait_loaded(2);
    ui.git('A');
    ui.wait("HEAD's message", |u| !u.app.message.is_empty());
    ui.git('c');
    ui.type_text("!");
    ui.key_with(KeyCode::Enter, KeyModifiers::CONTROL);
    ui.wait("the amend", |u| u.app.busy.is_some());
    ui.git('c');
    ui.type_text("?");
    release_commit(&s, &mut ui);
    assert_eq!(s.log(), ["Add a fourth note!", "Add notes"]);
    assert_eq!(ui.app.message.text(), "Add a fourth note!?");
    assert!(!ui.app.amend);

    // Turning amend on and off again leaves the text alone.
    ui.key_with(KeyCode::Char('a'), KeyModifiers::ALT);
    ui.key_with(KeyCode::Char('a'), KeyModifiers::ALT);
    assert_eq!(ui.app.message.text(), "Add a fourth note!?");
}

#[test]
fn vim_keys_edit_and_commit_the_message() {
    let s = repo_with_change();
    let dir = tempfile::tempdir().expect("tempdir");
    let config = dir.path().join("tergi").join("config.toml");
    let mut ui = Ui::open_with_config(&s, Some(&config));
    ui.wait_loaded(2);
    ui.palette("use vim keys");
    assert!(ui.app.cfg.vim_keys);
    assert_eq!(
        std::fs::read_to_string(&config).expect("config"),
        "vim_keys = true\n"
    );
    ui.git('a');
    ui.settle();

    // The box starts in insert mode, and Esc goes to normal mode
    // without leaving it.
    ui.git('c');
    assert!(ui.screen().contains("-- INSERT --"), "{}", ui.screen());
    ui.type_text("Fix the bug");
    ui.key(KeyCode::Enter);
    ui.type_text("Details");
    ui.key(KeyCode::Esc);
    assert_eq!(ui.app.focus, Focus::Message);
    assert_eq!(ui.app.vim_mode(), Some(Mode::Normal));
    assert!(ui.screen().contains("-- NORMAL --"), "{}", ui.screen());
    ui.type_text("dd");
    ui.type_text("0cwRepair");
    ui.key(KeyCode::Esc);
    assert_eq!(ui.app.message.text(), "Repair the bug");
    // The register is the app's, so it outlives the box. `cw` put the
    // word it changed there.
    assert_eq!(ui.app.register.text(), "Fix");
    // Visual mode shows beside the title, and Esc there stays in the box.
    ui.type_text("wv");
    assert_eq!(ui.app.vim_mode(), Some(Mode::Visual));
    assert!(ui.screen().contains("-- VISUAL --"), "{}", ui.screen());
    ui.key(KeyCode::Esc);
    assert_eq!(ui.app.focus, Focus::Message);
    ui.type_text("vey");
    assert_eq!(ui.app.register.text(), "the");
    assert_eq!(ui.app.vim_mode(), Some(Mode::Normal));

    ui.type_text("ZZ");
    ui.wait("the new commit", |u| {
        u.app.history.commits.len() == 3 && u.app.message.is_empty()
    });
    assert_eq!(s.log()[0], "Repair the bug");
    assert_eq!(ui.app.message.vim_mode(), Mode::Insert);

    // Esc in normal mode leaves the box, and it's in insert mode again
    // when it comes back.
    ui.git('c');
    ui.key(KeyCode::Esc);
    ui.type_text("i");
    ui.key(KeyCode::Esc);
    ui.key(KeyCode::Esc);
    assert_ne!(ui.app.focus, Focus::Message);
    ui.git('c');
    assert_eq!(ui.app.vim_mode(), Some(Mode::Insert));
    ui.key(KeyCode::Esc);
    assert_eq!(ui.app.cursor_mode(), Some(Mode::Normal));
    ui.key(KeyCode::Esc);
    assert_eq!(ui.app.cursor_mode(), None);
    ui.git('c');

    // One-line prompts don't take vim keys.
    ui.key(KeyCode::Esc);
    ui.key(KeyCode::Esc);
    ui.palette("tab width");
    assert_eq!(ui.app.vim_mode(), None);
    // They're always typing, so the cursor is insert mode's bar.
    assert_eq!(ui.app.cursor_mode(), Some(Mode::Insert));
    ui.key(KeyCode::Esc);
    assert!(ui.app.overlays.is_empty(), "{}", ui.screen());
    ui.key_with(KeyCode::Char('p'), KeyModifiers::CONTROL);
    assert_eq!(ui.app.cursor_mode(), Some(Mode::Insert));
    ui.key(KeyCode::Esc);
    assert_eq!(ui.app.cursor_mode(), None);
}

#[test]
fn rewords_a_commit_and_runs_a_plan() {
    let s = repo_with_change();
    s.sh(&["reset", "-q", "--hard"]);
    s.write("more.txt", "more\n");
    s.commit_all("Add more");
    let mut ui = Ui::open(&s);
    ui.wait_loaded(3);
    // Reword the oldest commit.
    ui.app.select_history(3);
    ui.dot('r');
    ui.wait("the message editor", |u| u.app.edit.is_some());
    ui.type_text(" file");
    ui.key_with(KeyCode::Enter, KeyModifiers::CONTROL);
    ui.settle();
    assert!(ui.app.edit.is_none());
    assert!(ui.app.overlays.is_empty(), "{}", ui.screen());
    assert_eq!(s.log(), ["Add more", "Add a fourth note", "Add notes file"]);
    ui.wait("the rewritten history", |u| {
        u.app.history.commits.len() == 3 && u.app.history.commits[2].summary == "Add notes file"
    });

    // Plan: fix up the newest into the middle one, and reword the middle.
    ui.app.select_history(3);
    ui.dot('i');
    ui.wait("the planner", |u| u.app.planner.is_some());
    assert_eq!(ui.app.planner.as_ref().map(|p| p.rows.len()), Some(3));
    ui.key(KeyCode::Char('f'));
    ui.key(KeyCode::Char('j'));
    ui.key(KeyCode::Char('r'));
    ui.wait("the message dialog", |u| {
        matches!(u.app.overlays.last(), Some(Overlay::Input(_)))
    });
    ui.type_text("!");
    ui.key_with(KeyCode::Enter, KeyModifiers::CONTROL);
    assert!(ui.app.overlays.is_empty(), "{}", ui.screen());
    ui.key(KeyCode::Enter);
    ui.settle();
    assert!(ui.app.overlays.is_empty(), "{}", ui.screen());
    assert!(ui.app.planner.is_none());
    assert_eq!(s.log(), ["Add a fourth note!", "Add notes file"]);
    assert!(s.file("more.txt").exists());
}

/// `.E` takes a commit off the branch with its changes staged and its
/// message in the message box. Committing puts it back, and finishes the
/// rebase when nothing is left to commit.
#[test]
fn edits_the_contents_of_a_commit() {
    let s = Scratch::new();
    s.write("a.txt", "a\n");
    s.commit_all("Add a");
    s.write("b.txt", "b\n");
    s.commit_all("Add b");
    s.write("c.txt", "c\n");
    s.commit_all("Add c");
    let mut ui = Ui::open(&s);
    ui.wait_loaded(3);
    ui.select_commit(2);
    ui.dot('E');
    ui.settle();
    ui.wait("the edit", |u| u.app.editing.is_some());
    assert_eq!(ui.app.message.text(), "Add b");
    assert_eq!(ui.app.focus, Focus::Message);
    assert!(
        ui.screen().contains("Commit the edit of"),
        "{}",
        ui.screen()
    );
    assert_eq!(s.sh(&["diff", "--cached", "--name-only"]), "b.txt\n");

    ui.type_text("!");
    ui.key_with(KeyCode::Enter, KeyModifiers::CONTROL);
    // The app may ask git whether anything is staged before it commits.
    ui.wait("the commit", |u| {
        u.app.editing.is_none() && u.app.busy.is_none()
    });
    assert!(ui.app.overlays.is_empty(), "{}", ui.screen());
    assert_eq!(s.log(), ["Add c", "Add b!", "Add a"], "{}", ui.screen());
    assert!(ui.app.message.is_empty());
    ui.wait("the rewritten history", |u| {
        u.app.history.commits.len() == 3 && u.app.history.commits[1].summary == "Add b!"
    });
}

/// Aborting the rebase that an edit stopped ends the edit.
#[test]
fn aborting_ends_an_edit_of_the_contents() {
    let s = Scratch::new();
    s.write("a.txt", "a\n");
    s.commit_all("Add a");
    s.write("b.txt", "b\n");
    s.commit_all("Add b");
    s.write("c.txt", "c\n");
    s.commit_all("Add c");
    let mut ui = Ui::open(&s);
    ui.wait_loaded(3);
    ui.select_commit(2);
    ui.dot('E');
    ui.settle();
    ui.wait("the edit", |u| u.app.editing.is_some());
    s.sh(&["rebase", "--abort"]);
    ui.app.refresh(tergi::app::REFRESH_ALL);
    ui.wait("the edit to end", |u| u.app.editing.is_none());
    assert_eq!(s.log(), ["Add c", "Add b", "Add a"]);
}

/// Commit everything as Ann, at a fixed time.
fn commit_as_ann(s: &Scratch, msg: &str) {
    s.sh(&["add", "-A"]);
    s.sh(&[
        "commit",
        "-q",
        "-m",
        msg,
        "--author=Ann <ann@example.com>",
        "--date=@1000000000 +0200",
    ]);
}

/// A commit to split, with two hunks in `a.txt` and a new `b.txt`, between
/// two others.
fn repo_to_split(msg: &str) -> Scratch {
    let s = Scratch::new();
    s.write("a.txt", "1\n2\n3\n4\n5\n6\n7\n8\n9\n");
    s.commit_all("Base");
    s.write("a.txt", "top\n1\n2\n3\n4\n5\n6\n7\n8\n9\nbottom\n");
    s.write("b.txt", "b\n");
    commit_as_ann(&s, msg);
    s.write("c.txt", "c\n");
    s.commit_all("Later");
    s
}

/// Select the middle commit of `repo_to_split` and start splitting it.
fn start_split(s: &Scratch) -> Ui {
    let mut ui = Ui::open(s);
    ui.wait_loaded(3);
    ui.select_commit(2);
    ui.dot('S');
    ui.wait("the split", |u| {
        u.app.split.is_some()
            && u.app.detail.source == Source::Split(u.app.history.commits[1].id)
            && u.app.detail.commit.is_some()
    });
    assert_eq!(ui.app.focus, Focus::Detail);
    ui
}

/// The row of the file at `path` in the commit's diff.
fn file_row(ui: &Ui, path: &str) -> usize {
    let files = &ui.app.detail.commit.as_ref().expect("commit").files;
    let fi = files
        .iter()
        .position(|f| f.path() == path.as_bytes())
        .expect("file");
    ui.app
        .detail
        .rows
        .iter()
        .position(|r| matches!(r, Row::File { file, .. } if *file == fi))
        .expect("file row")
}

fn author_of(s: &Scratch, rev: &str) -> String {
    s.sh(&["log", "-1", "--format=%an <%ae> %ad", "--date=raw", rev])
        .trim()
        .to_string()
}

fn edit_text(ui: &Ui) -> String {
    ui.app.edit.as_ref().expect("the editor").input.text.text()
}

/// Picking a file and a hunk of another one and splitting them out before
/// the commit makes a commit of them with a new message and the original
/// author, and leaves the rest with the original message.
#[test]
fn splits_picked_changes_out_before_a_commit() {
    let s = repo_to_split("Change things\n\nCo-authored-by: Bo <bo@example.com>");
    let mut ui = start_split(&s);
    assert!(ui.screen().contains("Splitting"), "{}", ui.screen());
    // The cursor starts on the first file, and Space picks all of it, and
    // takes it out again.
    assert_eq!(ui.app.detail.cursor, file_row(&ui, "a.txt"));
    ui.key(KeyCode::Char(' '));
    assert!(
        ui.screen()
            .contains("Picked 2 changed lines in 1 of 2 files"),
        "{}",
        ui.screen()
    );
    ui.key(KeyCode::Char(' '));
    assert!(ui.app.split.as_ref().is_some_and(|s| s.is_empty()));

    // Pick the first hunk of a.txt, and all of b.txt.
    let hunk = file_row(&ui, "a.txt") + 1;
    assert!(matches!(
        ui.app.detail.rows[hunk],
        Row::Hunk { hunk: 0, .. }
    ));
    ui.app.detail_move_to(hunk, false);
    ui.key(KeyCode::Char(' '));
    ui.app.detail_move_to(file_row(&ui, "b.txt"), false);
    ui.key(KeyCode::Char(' '));
    assert!(
        ui.screen()
            .contains("Picked 2 changed lines in 2 of 2 files"),
        "{}",
        ui.screen()
    );

    // The message starts with the co-authors, below an empty subject.
    ui.key(KeyCode::Char('b'));
    assert_eq!(edit_text(&ui), "\n\nCo-authored-by: Bo <bo@example.com>");
    ui.type_text("Add the top and b");
    ui.key_with(KeyCode::Enter, KeyModifiers::CONTROL);
    ui.wait("the split to finish", |u| {
        u.app.split.is_none() && u.app.busy.is_none()
    });
    assert!(ui.app.overlays.is_empty(), "{}", ui.screen());
    assert_eq!(
        s.log(),
        ["Later", "Change things", "Add the top and b", "Base"],
        "{}",
        ui.screen()
    );
    let ann = "Ann <ann@example.com> 1000000000 +0200";
    assert_eq!(author_of(&s, "HEAD~1"), ann);
    assert_eq!(author_of(&s, "HEAD~2"), ann);
    assert_eq!(
        s.sh(&["log", "-1", "--format=%B", "HEAD~2"]),
        "Add the top and b\n\nCo-authored-by: Bo <bo@example.com>\n\n"
    );
    assert_eq!(
        s.sh(&["show", "HEAD~2:a.txt"]),
        "top\n1\n2\n3\n4\n5\n6\n7\n8\n9\n"
    );
    assert_eq!(
        s.sh(&["diff", "--name-only", "HEAD~2", "HEAD~1"]),
        "a.txt\n"
    );
    // The pane goes back to what the history selects.
    ui.wait("the history", |u| u.app.history.commits.len() == 4);
    assert!(matches!(ui.app.detail.source, Source::Commit(_)));
}

/// Splitting out after the commit asks again for a message if none is
/// written.
#[test]
fn splits_picked_changes_out_after_a_commit() {
    let s = repo_to_split("Change things");
    let mut ui = start_split(&s);
    // Nothing is picked yet.
    ui.key(KeyCode::Char('a'));
    assert!(ui.app.edit.is_none());
    ui.app.detail_move_to(file_row(&ui, "b.txt"), false);
    ui.key(KeyCode::Char(' '));
    ui.key(KeyCode::Char('a'));
    assert_eq!(edit_text(&ui), "");
    ui.key_with(KeyCode::Enter, KeyModifiers::CONTROL);
    assert!(ui.app.edit.is_some(), "{}", ui.screen());
    assert!(ui.app.busy.is_none());
    ui.type_text("Add b");
    ui.key_with(KeyCode::Enter, KeyModifiers::CONTROL);
    ui.wait("the split to finish", |u| {
        u.app.split.is_none() && u.app.busy.is_none()
    });
    assert_eq!(
        s.log(),
        ["Later", "Add b", "Change things", "Base"],
        "{}",
        ui.screen()
    );
    assert_eq!(
        s.sh(&["diff", "--name-only", "HEAD~2", "HEAD~1"]),
        "b.txt\n"
    );
}

/// While a commit is being split, the history and the sidebar take no
/// clicks, focus stays in the detail pane, and the git menu doesn't open.
/// Esc asks before it drops what is picked.
#[test]
fn splitting_keeps_to_the_detail_pane() {
    let s = repo_to_split("Change things");
    let mut ui = Ui::open(&s);
    ui.wait_loaded(3);
    ui.select_commit(2);
    let row = ui.find_hit(|t| *t == Target::HistoryRow(3));
    let before = ui.term.backend().buffer()[(row.x + 4, row.y)].fg;
    ui.dot('S');
    ui.wait("the split", |u| {
        u.app.split.is_some() && u.app.detail.commit.is_some()
    });
    // The history is drawn faded.
    let after = ui.term.backend().buffer()[(row.x + 4, row.y)].fg;
    assert_ne!(before, after);
    let selected = ui.app.history.selected;
    ui.click(MouseButton::Left, row);
    assert_eq!(ui.app.history.selected, selected);
    assert!(ui.app.split.is_some());
    ui.key(KeyCode::Tab);
    assert_eq!(ui.app.focus, Focus::Detail);
    ui.key(KeyCode::Char(','));
    assert!(ui.app.overlays.is_empty(), "{}", ui.screen());
    assert!(
        ui.screen().contains("Finish splitting the commit"),
        "{}",
        ui.screen()
    );

    // With nothing picked, Esc stops at once.
    ui.key(KeyCode::Esc);
    assert!(ui.app.split.is_none());
    ui.wait("the commit", |u| {
        matches!(u.app.detail.source, Source::Commit(_)) && u.app.detail.commit.is_some()
    });

    ui.dot('S');
    ui.wait("the split", |u| {
        u.app.split.is_some() && u.app.detail.commit.is_some()
    });
    ui.key(KeyCode::Char(' '));
    ui.key(KeyCode::Esc);
    assert!(
        matches!(ui.app.overlays.last(), Some(Overlay::Confirm { .. })),
        "{}",
        ui.screen()
    );
    ui.key(KeyCode::Char('y'));
    assert!(ui.app.split.is_none());
    assert_eq!(s.log(), ["Later", "Change things", "Base"]);
}

/// The message editor takes the place of the commit message in the
/// detail pane, rather than opening a dialog.
#[test]
fn edits_the_message_where_the_commit_shows_it() {
    let s = Scratch::new();
    s.write("a.txt", "a\n");
    s.commit_all("Add a");
    s.write("b.txt", "b\n");
    s.commit_all("Add b\n\nThe body of the message.");
    let mut ui = Ui::open(&s);
    ui.wait_loaded(2);
    ui.select_commit(1);
    let shows = |ui: &Ui, text: &str| ui.screen().matches(text).count();
    assert_eq!(shows(&ui, "The body of the message."), 1, "{}", ui.screen());

    ui.dot('r');
    ui.wait("the message editor", |u| u.app.edit.is_some());
    assert!(ui.app.overlays.is_empty());
    let editor = ui.find_hit(|t| *t == Target::Edit);
    let detail = ui.app.areas.detail;
    assert!(
        editor.y > detail.y && editor.x > detail.x && editor.right() <= detail.right(),
        "{editor:?} isn't in the detail pane {detail:?}"
    );
    assert!(ui.screen().contains("Reword commit"), "{}", ui.screen());
    // The editor holds the message, and the header leaves it out.
    assert_eq!(shows(&ui, "The body of the message."), 1, "{}", ui.screen());
    assert!(!ui.app.detail.rows.is_empty());
    assert!(ui.screen().contains("Author"), "{}", ui.screen());

    // The rest of the screen can't be clicked while the editor is open.
    let other = ui.find_hit(|t| *t == Target::HistoryRow(2));
    ui.click(MouseButton::Left, other);
    assert!(ui.app.edit.is_some());
    assert_eq!(ui.app.history.current_row(), 1);

    // Esc cancels, and the message comes back.
    ui.type_text("!");
    ui.key(KeyCode::Esc);
    ui.draw();
    assert!(ui.app.edit.is_none());
    assert_eq!(shows(&ui, "The body of the message."), 1, "{}", ui.screen());
    assert!(!ui.screen().contains("message.!"), "{}", ui.screen());
    assert_eq!(s.log(), ["Add b", "Add a"]);

    // The Save hint saves.
    ui.dot('r');
    ui.wait("the message editor", |u| u.app.edit.is_some());
    ui.type_text("!");
    let save = ui.find_hit(|t| *t == Target::Button(Cmd::SubmitInput));
    ui.click(MouseButton::Left, save);
    ui.settle();
    assert!(ui.app.edit.is_none());
    assert_eq!(
        s.sh(&["log", "-1", "--format=%B"]).trim(),
        "Add b\n\nThe body of the message.!"
    );
}

#[test]
fn the_message_editor_closes_when_its_commit_goes_away() {
    let s = four_commits();
    let mut ui = Ui::open(&s);
    ui.wait_loaded(4);
    ui.select_commit(2);
    ui.dot('r');
    ui.wait("the message editor", |u| u.app.edit.is_some());
    // Rewrite the branch behind the app's back.
    s.sh(&["reset", "-q", "--hard", "HEAD~2"]);
    ui.run_cmd(Cmd::Refresh);
    ui.wait("the editor to close", |u| u.app.edit.is_none());
    ui.wait("the new history", |u| u.app.history.commits.len() == 2);
    assert!(!ui.app.detail.hide_message);
    let status = ui.app.status.as_ref().map(|s| s.0.clone());
    assert!(
        status
            .as_deref()
            .is_some_and(|s| s.contains("no longer selected")),
        "{status:?}"
    );
}

/// `main` at "one", with "two" and "three" ahead of it on `ahead`, and
/// "aside" on `aside`, which forks before "one".
fn branch_behind() -> Scratch {
    let s = Scratch::new();
    s.write("zero.txt", "zero\n");
    s.commit_all("zero");
    s.sh(&["checkout", "-q", "-b", "aside"]);
    s.write("aside.txt", "aside\n");
    s.commit_all("aside");
    s.sh(&["checkout", "-q", "main"]);
    s.write("one.txt", "one\n");
    s.commit_all("one");
    s.sh(&["checkout", "-q", "-b", "ahead"]);
    for name in ["two", "three"] {
        s.write(&format!("{name}.txt"), &format!("{name}\n"));
        s.commit_all(name);
    }
    s.sh(&["checkout", "-q", "main"]);
    s
}

/// Select the commit at `rev` in the history.
fn select_rev(ui: &mut Ui, s: &Scratch, rev: &str) {
    let id = s.sh(&["rev-parse", rev]);
    let i = ui
        .app
        .history
        .commits
        .iter()
        .position(|c| c.id.to_string() == id.trim())
        .expect("commit in the history");
    ui.select_commit(i + 1);
}

fn fast_forward_label(ui: &Ui) -> Option<String> {
    ui.app
        .actions(Context::History)
        .into_iter()
        .find(|a| matches!(a.cmd, Cmd::FastForward { .. }))
        .map(|a| a.label)
}

/// The graph next to the working directory and each commit, two rows for
/// each, down to the last commit.
fn graph_lines(ui: &Ui) -> String {
    let a = ui.app.areas.history;
    let rows = ui.app.history.row_count() * 2;
    let screen = ui.screen();
    let lines = screen.lines().skip(usize::from(a.y)).take(rows);
    let graph = lines.map(|l| {
        let cells = l.chars().skip(usize::from(a.x) + 1);
        let graph: String = cells
            .take_while(|c| " ◌●◉│─╮╯╰╭┤├┴┬┼".contains(*c))
            .collect();
        graph.trim_end().to_string()
    });
    graph.collect::<Vec<_>>().join("\n")
}

/// The working directory is on top of `HEAD`, so commits that aren't in
/// `HEAD` go to the right of the line between the two.
#[test]
fn commits_ahead_of_head_are_beside_its_line() {
    let s = branch_behind();
    s.sh(&["branch", "-D", "aside"]);
    let mut ui = Ui::open(&s);
    ui.wait_loaded(4);
    insta::assert_snapshot!(graph_lines(&ui), @r"
    ◌
    │
    │ ●
    │ │
    │ ●
    │ │
    ◉─╯
    │
    ●
    ");

    // Both branches are tips already, so only `HEAD` changes.
    s.sh(&["checkout", "-q", "ahead"]);
    ui.run_cmd(Cmd::Refresh);
    ui.wait("the new layout", |u| {
        !u.app.history.loading
            && u.app.history.head == u.app.refs.head
            && u.app
                .refs
                .head_branch
                .as_ref()
                .is_some_and(|b| b == "ahead")
    });
    insta::assert_snapshot!(graph_lines(&ui), @r"
    ◌
    │
    ◉
    │
    ●
    │
    ●
    │
    ●
    ");
}

#[test]
fn fast_forwards_only_to_commits_ahead() {
    let s = branch_behind();
    let mut ui = Ui::open(&s);
    ui.wait_loaded(5);
    for rev in ["main", "main~1", "aside"] {
        select_rev(&mut ui, &s, rev);
        assert_eq!(fast_forward_label(&ui), None, "{rev}");
    }
    select_rev(&mut ui, &s, "ahead~1");
    assert_eq!(
        fast_forward_label(&ui).as_deref(),
        Some("Fast-forward main to here")
    );

    // An uncommitted change to a file the commits don't touch stays.
    s.write("zero.txt", "changed\n");
    select_rev(&mut ui, &s, "ahead");
    ui.dot('F');
    ui.settle();
    assert!(ui.app.overlays.is_empty(), "{}", ui.screen());
    assert_eq!(s.sh(&["rev-parse", "main"]), s.sh(&["rev-parse", "ahead"]));
    assert_eq!(s.sh(&["symbolic-ref", "--short", "HEAD"]).trim(), "main");
    assert_eq!(s.read("three.txt"), "three\n");
    assert_eq!(s.read("zero.txt"), "changed\n");

    // With a detached HEAD, there is no branch to move.
    s.sh(&["checkout", "-q", "--detach", "main~2"]);
    ui.run_cmd(Cmd::Refresh);
    ui.wait("the detached HEAD", |u| u.app.refs.head_branch.is_none());
    select_rev(&mut ui, &s, "ahead");
    assert_eq!(fast_forward_label(&ui), None);
}

#[test]
fn fast_forward_fails_rather_than_lose_changes() {
    let s = branch_behind();
    s.write("one.txt", "mine\n");
    s.sh(&["checkout", "-q", "ahead"]);
    s.write("one.txt", "theirs\n");
    s.commit_all("change one");
    s.sh(&["checkout", "-q", "main"]);
    s.write("one.txt", "mine\n");
    let main_before = s.sh(&["rev-parse", "main"]);
    let mut ui = Ui::open(&s);
    ui.wait_loaded(6);
    select_rev(&mut ui, &s, "ahead");
    ui.dot('F');
    ui.settle();
    match ui.app.overlays.last() {
        Some(Overlay::Message {
            body, error: true, ..
        }) => assert!(body.as_str().contains("one.txt"), "{body}"),
        _ => panic!("no error\n{}", ui.screen()),
    }
    assert_eq!(s.sh(&["rev-parse", "main"]), main_before);
    assert_eq!(s.read("one.txt"), "mine\n");
}

#[test]
fn rebases_the_current_branch_onto_a_commit() {
    let s = branch_behind();
    let mut ui = Ui::open(&s);
    ui.wait_loaded(5);
    let rebase = |ui: &Ui| {
        ui.app
            .actions(Context::History)
            .into_iter()
            .find(|a| matches!(a.cmd, Cmd::RebaseOnto(_)))
            .map(|a| (a.label, a.enabled))
    };
    select_rev(&mut ui, &s, "main");
    assert_eq!(
        rebase(&ui),
        Some(("Rebase main onto this commit".to_string(), false))
    );

    // A commit with no branch at it, and an uncommitted change that
    // comes back afterwards.
    s.sh(&["checkout", "-q", "aside"]);
    s.write("aside2.txt", "aside2\n");
    s.commit_all("aside2");
    s.sh(&["checkout", "-q", "main"]);
    s.write("zero.txt", "changed\n");
    ui.run_cmd(Cmd::Refresh);
    ui.wait_loaded(6);
    select_rev(&mut ui, &s, "aside~1");
    assert_eq!(
        rebase(&ui),
        Some(("Rebase main onto this commit".to_string(), true))
    );
    ui.dot('R');
    ui.settle();
    assert!(ui.app.overlays.is_empty(), "{}", ui.screen());
    assert_eq!(s.log(), ["one", "aside", "zero"]);
    assert_eq!(s.sh(&["symbolic-ref", "--short", "HEAD"]).trim(), "main");
    assert_eq!(s.read("zero.txt"), "changed\n");

    // With a detached HEAD, there is no branch to rebase.
    s.sh(&["checkout", "-q", "--detach", "main~1"]);
    ui.run_cmd(Cmd::Refresh);
    ui.wait("the detached HEAD", |u| u.app.refs.head_branch.is_none());
    select_rev(&mut ui, &s, "ahead");
    assert_eq!(rebase(&ui), None);
}

/// Commits "one" to "four", each adding a file.
fn four_commits() -> Scratch {
    let s = Scratch::new();
    for name in ["one", "two", "three", "four"] {
        s.write(&format!("{name}.txt"), &format!("{name}\n"));
        s.commit_all(name);
    }
    s
}

#[test]
fn squashes_commits_selected_with_v() {
    let s = four_commits();
    let mut ui = Ui::open(&s);
    ui.wait_loaded(4);
    ui.app.select_history(2);
    ui.key(KeyCode::Char('v'));
    ui.key(KeyCode::Char('j'));
    assert_eq!(ui.app.history.marked_rows(), [2, 3]);
    ui.dot('s');
    ui.wait("the message editor", |u| u.app.edit.is_some());
    let text = ui.app.edit.as_ref().map(|e| e.input.text.text());
    assert_eq!(text.as_deref(), Some("two\n\nthree"));
    // Cancelling keeps the selection.
    ui.key(KeyCode::Esc);
    assert!(ui.app.edit.is_none());
    assert_eq!(ui.app.history.marked_rows(), [2, 3]);
    ui.dot('s');
    ui.wait("the message editor", |u| u.app.edit.is_some());
    ui.type_text("!");
    ui.key_with(KeyCode::Enter, KeyModifiers::CONTROL);
    ui.settle();
    assert!(ui.app.overlays.is_empty(), "{}", ui.screen());
    assert_eq!(s.log(), ["four", "two", "one"]);
    assert_eq!(
        s.sh(&["log", "-1", "--format=%B", "HEAD~1"]).trim(),
        "two\n\nthree!"
    );
    assert!(!ui.app.history.marking());
}

#[test]
fn fixes_up_commits_selected_with_v() {
    let s = four_commits();
    let mut ui = Ui::open(&s);
    ui.wait_loaded(4);
    ui.app.select_history(2);
    ui.key(KeyCode::Char('v'));
    ui.key(KeyCode::Char('j'));
    ui.dot('f');
    ui.settle();
    assert!(ui.app.overlays.is_empty(), "{}", ui.screen());
    assert_eq!(s.log(), ["four", "two", "one"]);
    assert!(!ui.app.history.marking());
}

/// A branch "side" that changes `a.txt`, and a commit "main" next to it
/// that adds `b.txt`. Returns their ids.
fn two_branches(s: &Scratch) -> (tergi::git::ObjectId, tergi::git::ObjectId) {
    s.write("a.txt", "base\n");
    s.commit_all("base");
    s.sh(&["checkout", "-q", "-b", "side"]);
    s.write("a.txt", "side\n");
    let side = s.commit_all("side");
    s.sh(&["checkout", "-q", "main"]);
    s.write("b.txt", "main\n");
    let main = s.commit_all("main");
    let id = |h: &str| tergi::git::ObjectId::from_hex(h.trim().as_bytes()).expect("id");
    (id(&side), id(&main))
}

#[test]
fn compares_the_ends_of_a_selection() {
    let s = Scratch::new();
    let (side, main) = two_branches(&s);
    let mut ui = Ui::open(&s);
    ui.wait_loaded(3);
    let row = |ui: &Ui, id| ui.app.history.index[&id] + 1;
    let (a, b) = (row(&ui, side), row(&ui, main));
    ui.select_commit(a);
    ui.key(KeyCode::Char('v'));
    // Selecting only one commit still shows that commit.
    assert_eq!(ui.app.detail.source, Source::Commit(side));
    ui.app.select_history(b);
    // The diff goes from the commit lower down to the one above it.
    let (from, to) = if a > b { (side, main) } else { (main, side) };
    assert_eq!(ui.app.detail.source, Source::Compare { from, to });
    ui.wait("the comparison to load", |u| u.app.detail.commit.is_some());
    let detail = ui.app.detail.commit.clone().expect("a comparison");
    assert_eq!(detail.id, to);
    assert_eq!(detail.base.as_ref().map(|b| b.id), Some(from));
    let files: Vec<String> = detail.files.iter().map(|f| f.path().to_string()).collect();
    assert_eq!(files, ["a.txt", "b.txt"]);
    let screen = ui.screen();
    assert!(screen.contains("Changes between two commits"), "{screen}");
    assert!(
        screen.contains(&format!("From       {}", &from.to_string()[..7])),
        "{screen}"
    );
    assert!(
        screen.contains(&format!("To         {}", &to.to_string()[..7])),
        "{screen}"
    );

    // Clicking a commit's line copies its hash.
    let i = (0..ui.app.detail.meta.len())
        .find(|&m| ui.app.detail.meta[m].line.to_string().starts_with("From"))
        .expect("a From line");
    let r = ui.doc_row(|r| *r == Row::Meta(i));
    ui.click(MouseButton::Left, r);
    assert_eq!(ui.app.clipboard, Some(from.to_string()));

    // Ending the selection shows the selected commit again.
    ui.app.focus = tergi::app::Focus::History;
    ui.key(KeyCode::Esc);
    assert_eq!(ui.app.detail.source, Source::Commit(main));
}

#[test]
fn comparison_ends_when_a_rewrite_drops_its_commits() {
    let s = four_commits();
    let mut ui = Ui::open(&s);
    ui.wait_loaded(4);
    ui.app.select_history(1);
    ui.key(KeyCode::Char('v'));
    ui.key(KeyCode::Char('j'));
    assert!(matches!(ui.app.detail.source, Source::Compare { .. }));
    s.sh(&["reset", "-q", "--hard", "HEAD~2"]);
    s.write("five.txt", "five\n");
    s.commit_all("five");
    ui.run_cmd(Cmd::Refresh);
    ui.wait("the new history", |u| {
        !u.app.history.loading && u.app.history.commits.len() == 3
    });
    assert!(!ui.app.history.marking());
    let id = ui
        .app
        .history
        .selected_commit()
        .map(|c| c.id)
        .expect("a commit");
    assert_eq!(ui.app.detail.source, Source::Commit(id));
}

#[test]
fn a_picked_commit_that_is_gone_leaves_the_detail_pane() {
    let s = four_commits();
    let mut ui = Ui::open(&s);
    ui.wait_loaded(4);
    ui.app.select_history(1);
    ui.key(KeyCode::Char(' '));
    ui.key(KeyCode::Char('j'));
    ui.key(KeyCode::Char('j'));
    let (four, two) = (ui.app.history.commits[0].id, ui.app.history.commits[2].id);
    assert_eq!(ui.app.detail.source, Source::Commit(four));
    s.sh(&["commit", "-q", "--amend", "-m", "new"]);
    ui.run_cmd(Cmd::Refresh);
    ui.wait("the new history", |u| {
        !u.app.history.loading && u.app.history.commits[0].summary == "new"
    });
    assert!(!ui.app.history.marking());
    assert_eq!(ui.app.history.selected_row(), Some(3));
    assert_eq!(ui.app.detail.source, Source::Commit(two));
}

#[test]
fn selects_commits_with_shift_and_the_mouse() {
    let s = four_commits();
    let mut ui = Ui::open(&s);
    ui.wait_loaded(4);
    ui.app.select_history(1);
    // Shift with a letter is only the letter.
    ui.key_with(KeyCode::Char('G'), KeyModifiers::SHIFT);
    assert!(!ui.app.history.marking());
    ui.key(KeyCode::Char('g'));
    ui.key(KeyCode::Char('j'));
    ui.key_with(KeyCode::Down, KeyModifiers::SHIFT);
    ui.key_with(KeyCode::Down, KeyModifiers::SHIFT);
    assert_eq!(ui.app.history.marked_rows(), [1, 2, 3]);
    ui.key(KeyCode::Esc);
    assert!(!ui.app.history.marking());
    assert!(ui.app.overlays.is_empty(), "Esc only ends the selection");

    let row = |ui: &Ui, i: usize| ui.find_hit(|t| *t == Target::HistoryRow(i));
    let r = row(&ui, 2);
    ui.click(MouseButton::Left, r);
    let r = row(&ui, 4);
    ui.click_with(MouseButton::Left, r, KeyModifiers::SHIFT);
    assert_eq!(ui.app.history.marked_rows(), [2, 3, 4]);
    // A right click inside the selection keeps it, so its menu is about
    // all of them.
    let r = row(&ui, 3);
    ui.click(MouseButton::Right, r);
    assert_eq!(ui.app.history.marked_rows(), [2, 3, 4]);
    assert!(ui.screen().contains("Drop 3 commits"), "{}", ui.screen());
    ui.key(KeyCode::Char('d'));
    ui.key(KeyCode::Char('y'));
    ui.settle();
    assert_eq!(s.log(), ["four"]);

    // A plain click ends the selection.
    ui.wait_loaded(1);
    ui.app.select_history(1);
    ui.key(KeyCode::Char('v'));
    ui.key(KeyCode::Char('k'));
    assert_eq!(ui.app.history.marked_rows(), [1]);
    let r = row(&ui, 1);
    ui.click(MouseButton::Left, r);
    assert!(!ui.app.history.marking());
}

#[test]
fn selects_commits_apart_with_space_and_ctrl() {
    let s = four_commits();
    let mut ui = Ui::open(&s);
    ui.wait_loaded(4);
    let id = |ui: &Ui, row: usize| ui.app.history.commits[row - 1].id;
    let (four, two, one) = (id(&ui, 1), id(&ui, 3), id(&ui, 4));
    ui.app.select_history(1);
    ui.key(KeyCode::Char(' '));
    assert_eq!(ui.app.history.marked_rows(), [1]);
    // Moving leaves the selection as it is, and the pane keeps showing it.
    ui.key(KeyCode::Char('j'));
    ui.key(KeyCode::Char('j'));
    assert_eq!(ui.app.history.marked_rows(), [1]);
    assert_eq!(ui.app.detail.source, Source::Commit(four));
    ui.key(KeyCode::Char(' '));
    assert_eq!(ui.app.history.marked_rows(), [1, 3]);
    assert_eq!(
        ui.app.detail.source,
        Source::Compare {
            from: two,
            to: four
        }
    );
    assert!(ui.screen().contains("Unselect commit"), "{}", ui.screen());
    ui.key(KeyCode::Char(' '));
    assert_eq!(ui.app.history.marked_rows(), [1]);
    ui.key(KeyCode::Char(' '));

    // Ctrl and a click add a commit or take it out.
    let row = |ui: &Ui, i: usize| ui.find_hit(|t| *t == Target::HistoryRow(i));
    let r = row(&ui, 4);
    ui.click_with(MouseButton::Left, r, KeyModifiers::CONTROL);
    assert_eq!(ui.app.history.marked_rows(), [1, 3, 4]);
    let r = row(&ui, 1);
    ui.click_with(MouseButton::Left, r, KeyModifiers::CONTROL);
    assert_eq!(ui.app.history.marked_rows(), [3, 4]);
    assert_eq!(ui.app.detail.source, Source::Compare { from: one, to: two });

    // A range adds to the commits picked before. `v` again cancels only
    // the range, and Space keeps it.
    ui.key(KeyCode::Char('v'));
    assert_eq!(ui.app.history.marked_rows(), [1, 3, 4]);
    ui.key(KeyCode::Char('j'));
    assert_eq!(ui.app.history.marked_rows(), [1, 2, 3, 4]);
    ui.key(KeyCode::Char('v'));
    assert_eq!(ui.app.history.marked_rows(), [3, 4]);
    ui.key(KeyCode::Char('v'));
    ui.key(KeyCode::Char('k'));
    assert!(ui.screen().contains("Keep the range"), "{}", ui.screen());
    ui.key(KeyCode::Char(' '));
    ui.key(KeyCode::Char('j'));
    assert_eq!(ui.app.history.marked_rows(), [1, 2, 3, 4]);
    ui.key(KeyCode::Esc);
    assert!(!ui.app.history.marking());
    assert!(ui.app.history.marked_rows().is_empty());

    // Shift and a click make a range from the row a Ctrl click selected,
    // on top of the commits picked before.
    let r = row(&ui, 1);
    ui.click_with(MouseButton::Left, r, KeyModifiers::CONTROL);
    let r = row(&ui, 3);
    ui.click_with(MouseButton::Left, r, KeyModifiers::CONTROL);
    let r = row(&ui, 4);
    ui.click_with(MouseButton::Left, r, KeyModifiers::SHIFT);
    assert_eq!(ui.app.history.marked_rows(), [1, 3, 4]);
    let r = row(&ui, 3);
    ui.click_with(MouseButton::Left, r, KeyModifiers::SHIFT);
    assert_eq!(ui.app.history.marked_rows(), [1, 3]);

    // The menu acts on all of them.
    let r = row(&ui, 1);
    ui.click(MouseButton::Right, r);
    assert_eq!(ui.app.history.marked_rows(), [1, 3]);
    assert!(ui.screen().contains("Drop 2 commits"), "{}", ui.screen());
    ui.key(KeyCode::Char('d'));
    ui.key(KeyCode::Char('y'));
    ui.settle();
    assert_eq!(s.log(), ["three", "one"]);
    ui.wait_loaded(2);
    assert!(!ui.app.history.marking());
}

#[test]
fn squashes_commits_apart() {
    let s = four_commits();
    let mut ui = Ui::open(&s);
    ui.wait_loaded(4);
    ui.app.select_history(1);
    ui.key(KeyCode::Char(' '));
    ui.key(KeyCode::Char('j'));
    ui.key(KeyCode::Char('j'));
    ui.key(KeyCode::Char(' '));
    ui.dot('s');
    ui.wait("the message editor", |u| u.app.edit.is_some());
    let text = ui.app.edit.as_ref().map(|e| e.input.text.text());
    assert_eq!(text.as_deref(), Some("two\n\nfour"));
    ui.type_text("!");
    ui.key_with(KeyCode::Enter, KeyModifiers::CONTROL);
    ui.settle();
    assert!(ui.app.overlays.is_empty(), "{}", ui.screen());
    assert_eq!(s.log(), ["three", "two", "one"]);
    assert_eq!(
        s.sh(&["log", "-1", "--format=%B", "HEAD~1"]).trim(),
        "two\n\nfour!"
    );
    let files = s.sh(&["show", "--name-only", "--format=", "HEAD~1"]);
    assert_eq!(files.lines().collect::<Vec<_>>(), ["four.txt", "two.txt"]);
}

/// Open the planner on three commits. Its rows are newest first.
fn open_planner(s: &Scratch) -> Ui {
    s.sh(&["reset", "-q", "--hard"]);
    s.write("more.txt", "more\n");
    s.commit_all("Add more");
    let mut ui = Ui::open(s);
    ui.wait_loaded(3);
    ui.app.select_history(3);
    ui.dot('i');
    ui.wait("the planner", |u| u.app.planner.is_some());
    ui
}

#[test]
fn the_planner_asks_for_a_message_after_its_row_moves() {
    let s = repo_with_change();
    let mut ui = open_planner(&s);
    // Move the row down before git has answered with its message.
    ui.key(KeyCode::Char('r'));
    ui.key(KeyCode::Char('J'));
    ui.wait("the message dialog", |u| {
        matches!(u.app.overlays.last(), Some(Overlay::Input(_)))
    });
    ui.type_text("!");
    ui.key_with(KeyCode::Enter, KeyModifiers::CONTROL);
    let row = &ui.app.planner.as_ref().expect("the planner").rows[1];
    assert_eq!(row.summary, "Add more");
    assert_eq!(row.action, PlanAction::Reword);
    assert!(
        row.message.as_deref().is_some_and(|m| m.contains('!')),
        "{row:?}"
    );
}

#[test]
fn a_reword_without_its_dialog_goes_back_to_pick() {
    let s = repo_with_change();
    let mut ui = open_planner(&s);
    // Another dialog opens before git has answered with the message.
    ui.key(KeyCode::Char('r'));
    ui.key(KeyCode::Char('@'));
    ui.wait("the row to go back to pick", |u| {
        u.app
            .planner
            .as_ref()
            .is_some_and(|p| p.rows[0].action == PlanAction::Pick)
    });
    assert!(matches!(ui.app.overlays.as_slice(), [Overlay::Log { .. }]));
}

/// Open the planner on `n` commits.
fn open_long_planner(s: &Scratch, n: usize) -> Ui {
    many_commits(s, n);
    let mut ui = Ui::open(s);
    ui.wait_loaded(n);
    ui.app.select_history(n);
    ui.dot('i');
    ui.wait("the planner", |u| u.app.planner.is_some());
    ui
}

/// The rows of the planner that are on the screen.
fn planner_rows(ui: &Ui) -> Vec<usize> {
    ui.app
        .hits
        .iter()
        .filter_map(|(_, t)| match t {
            Target::PlannerRow(i) => Some(*i),
            _ => None,
        })
        .collect()
}

#[test]
fn the_selected_row_of_the_planner_stays_on_the_screen() {
    let s = Scratch::new();
    let mut ui = open_long_planner(&s, 40);
    let moves = [('j', 39), ('k', 39), ('J', 20), ('G', 1), ('K', 20)];
    for (c, times) in moves {
        for _ in 0..times {
            ui.key(KeyCode::Char(c));
            let selected = ui.app.planner.as_ref().expect("the planner").selected;
            assert!(
                planner_rows(&ui).contains(&selected),
                "row {selected} is off screen after {c}\n{}",
                ui.screen()
            );
        }
    }
}

/// Resize the window, and draw the next frame.
fn resize_and_draw(ui: &mut Ui, w: u16, h: u16) {
    resize(ui, w, h);
    ui.draw();
}

#[test]
fn a_short_window_shows_rows_of_the_plan() {
    let s = repo_with_change();
    let mut ui = open_planner(&s);
    ui.key(KeyCode::Char('j'));
    for h in (5..=14).chain((5..=14).rev()) {
        resize_and_draw(&mut ui, 80, h);
        let screen = ui.screen();
        assert!(planner_rows(&ui).contains(&1), "{h} rows\n{screen}");
        assert_eq!(screen.contains("Edit history"), h >= 7, "{screen}");
        assert_eq!(screen.contains("enter starts"), h >= 9, "{screen}");
    }
}

/// The top dialog's rows inside its frame, after checking that nothing is
/// drawn over the frame's last line.
fn dialog_lines(ui: &Ui) -> Vec<String> {
    let r = ui.find_hit(|t| matches!(t, Target::Overlay));
    let buf = ui.term.backend().buffer();
    let row = |y: u16| -> String { (r.x..r.right()).map(|x| buf[(x, y)].symbol()).collect() };
    let line = "─".repeat(usize::from(r.width) - 2);
    let screen = ui.screen();
    assert_eq!(row(r.bottom() - 1), format!("╰{line}╯"), "{screen}");
    (r.y + 1..r.bottom() - 1)
        .map(|y| row(y).trim_matches(['│', ' ']).to_string())
        .collect()
}

#[test]
fn dialogs_fit_in_a_short_window() {
    let s = repo_with_change();
    let mut ui = Ui::open(&s);
    ui.wait_loaded(2);

    // A question.
    let name = format!("{}end.txt", "long name ".repeat(16));
    let unit = Unit::File(Section::Unstaged, name.into());
    ui.run_cmd(Cmd::Discard(unit));
    assert!(matches!(
        ui.app.overlays.last(),
        Some(Overlay::Confirm { .. })
    ));
    for h in 5..=14 {
        resize_and_draw(&mut ui, 60, h);
        let lines = dialog_lines(&ui);
        let screen = ui.screen();
        assert!(!lines[0].is_empty() || !lines[1].is_empty(), "{screen}");
        let button = lines.last().expect("a line").contains("(y)");
        assert_eq!(button, h >= 6, "{screen}");
        // The text says so when some of it is missing.
        let whole = lines.iter().any(|l| l.contains(".txt"));
        assert_ne!(whole, screen.contains('…'), "{screen}");
        assert!(whole || h < 10, "{screen}");
    }
    ui.key(KeyCode::Esc);

    // An error. Its text scrolls.
    let text: Vec<String> = (0..10).map(|i| format!("line {i}")).collect();
    ui.app
        .show_error("Something failed", &anyhow::anyhow!(text.join("\n")));
    for h in 5..=16 {
        resize_and_draw(&mut ui, 60, h);
        let lines = dialog_lines(&ui);
        assert_eq!(lines[0], "line 0", "{}", ui.screen());
        let button = lines.last().expect("a line").contains("OK");
        assert_eq!(button, h >= 6, "{}", ui.screen());
        for _ in 0..10 {
            ui.key(KeyCode::Down);
            ui.draw();
        }
        assert!(
            dialog_lines(&ui).iter().any(|l| l == "line 9"),
            "{}",
            ui.screen()
        );
        for _ in 0..10 {
            ui.key(KeyCode::Up);
        }
    }
}

#[test]
fn a_text_box_keeps_its_cursor_in_a_short_window() {
    let s = repo_with_change();
    let mut ui = open_planner(&s);
    ui.key(KeyCode::Char('r'));
    ui.wait("the message dialog", |u| {
        matches!(u.app.overlays.last(), Some(Overlay::Input(_)))
    });
    for i in 0..10 {
        ui.key(KeyCode::Enter);
        ui.type_text(&format!("line {i}"));
    }
    for h in 5..=20 {
        resize_and_draw(&mut ui, 80, h);
        let lines = dialog_lines(&ui);
        let screen = ui.screen();
        assert!(lines.iter().any(|l| l == "line 9"), "{screen}");
        let button = lines.last().expect("a line").contains("ctrl+enter");
        assert_eq!(button, h >= 6, "{screen}");
        let text = ui.app.areas.input;
        let at = ui.term.get_cursor_position().expect("cursor");
        assert!(text.contains(at), "{at} isn't in {text}\n{screen}");
    }
}

/// What is typed has to show somewhere.
#[test]
fn the_message_box_shows_while_it_has_the_focus() {
    let s = repo_with_change();
    let mut ui = Ui::open(&s);
    ui.wait_loaded(2);
    ui.git('c');
    for i in 0..10 {
        ui.type_text(&format!("line {i}"));
        ui.key(KeyCode::Enter);
    }
    ui.type_text("end");
    for w in [100, 30, 23, 12] {
        for h in 5..=20 {
            resize_and_draw(&mut ui, w, h);
            let screen = ui.screen();
            assert!(screen.contains("end"), "{w}x{h}\n{screen}");
            let m = ui.app.areas.message;
            let at = ui.term.get_cursor_position().expect("cursor");
            assert!(m.contains(at), "{at} isn't in {m}\n{screen}");
        }
    }
    // Without the focus, a short pane is all changes.
    ui.key(KeyCode::Esc);
    assert_eq!(ui.app.focus, Focus::Detail);
    resize_and_draw(&mut ui, 100, 12);
    assert_eq!(ui.app.areas.message.height, 0, "{}", ui.screen());
    resize_and_draw(&mut ui, 100, 13);
    assert!(ui.app.areas.message.height > 0, "{}", ui.screen());
}

/// Without room for both, the history and the detail pane take turns.
#[test]
fn a_narrow_window_shows_the_pane_with_the_focus() {
    let s = repo_with_change();
    let mut ui = Ui::open(&s);
    ui.wait_loaded(2);
    for w in [10, 22, 24, 25] {
        resize_and_draw(&mut ui, w, 30);
        let areas = |ui: &Ui| (ui.app.areas.history_frame, ui.app.areas.detail_frame);
        ui.key(KeyCode::Char('2'));
        ui.draw();
        let (history, detail) = areas(&ui);
        assert!(history.width > 2, "{}", ui.screen());
        assert_eq!(detail.width > 2, w == 25, "{}", ui.screen());
        ui.key(KeyCode::Char('3'));
        ui.draw();
        let (history, detail) = areas(&ui);
        assert!(detail.width > 2, "{}", ui.screen());
        assert_eq!(history.width > 2, w == 25, "{}", ui.screen());
    }
    // The editor for a message is in the detail pane.
    resize_and_draw(&mut ui, 20, 30);
    ui.select_commit(1);
    ui.key(KeyCode::Char('2'));
    ui.dot('r');
    ui.wait("the editor", |u| u.app.edit.is_some());
    ui.draw();
    assert!(ui.screen().contains("Reword commit"), "{}", ui.screen());
}

/// Turn the wheel by `lines`, down or, if it's negative, up. The frame is
/// drawn after each step.
fn wheel(ui: &mut Ui, lines: isize) {
    let kind = if lines < 0 {
        MouseEventKind::ScrollUp
    } else {
        MouseEventKind::ScrollDown
    };
    for _ in 0..lines.unsigned_abs() {
        ui.mouse(kind, 20, 5);
    }
}

#[test]
fn the_wheel_scrolls_the_planner_past_the_selection() {
    let s = Scratch::new();
    let mut ui = open_long_planner(&s, 40);
    let selected = |u: &Ui| u.app.planner.as_ref().expect("the planner").selected;
    let n = planner_rows(&ui).len();
    assert!(n < 30, "{}", ui.screen());
    wheel(&mut ui, 3);
    assert_eq!(planner_rows(&ui), (3..3 + n).collect::<Vec<_>>());
    assert_eq!(selected(&ui), 0);
    // It stops at the end, and comes back right away.
    wheel(&mut ui, 60);
    assert_eq!(planner_rows(&ui), (40 - n..40).collect::<Vec<_>>());
    wheel(&mut ui, -1);
    assert_eq!(planner_rows(&ui), (39 - n..39).collect::<Vec<_>>());

    // A click selects the row under the mouse, and doesn't scroll.
    let row = ui.find_hit(|t| *t == Target::PlannerRow(30));
    ui.click(MouseButton::Left, row);
    assert_eq!(selected(&ui), 30);
    assert_eq!(planner_rows(&ui), (39 - n..39).collect::<Vec<_>>());

    // Moving the selection, or the selected row, brings it back.
    wheel(&mut ui, -60);
    ui.key(KeyCode::Char('j'));
    assert_eq!(planner_rows(&ui), (32 - n..32).collect::<Vec<_>>());
    wheel(&mut ui, -60);
    ui.key(KeyCode::Char('J'));
    assert_eq!(planner_rows(&ui), (33 - n..33).collect::<Vec<_>>());
    wheel(&mut ui, 60);
    ui.key(KeyCode::Char('g'));
    assert_eq!(planner_rows(&ui), (0..n).collect::<Vec<_>>());
    // That's so even if it can't move any further.
    wheel(&mut ui, 60);
    ui.key(KeyCode::Char('k'));
    assert_eq!(planner_rows(&ui), (0..n).collect::<Vec<_>>());
}

#[test]
fn resizing_keeps_the_planner_scrolled() {
    let s = Scratch::new();
    let mut ui = open_long_planner(&s, 40);
    // The selected row stays on the screen if it was there.
    ui.key(KeyCode::Char('G'));
    resize_and_draw(&mut ui, 140, 20);
    assert!(planner_rows(&ui).contains(&39), "{}", ui.screen());
    // There are no empty lines at the end when there's more room.
    resize_and_draw(&mut ui, 140, 36);
    assert_eq!(planner_rows(&ui).last(), Some(&39));
    assert_eq!(
        planner_rows(&ui).len(),
        usize::from(ui.app.areas.planner_rows.height)
    );
    // Otherwise the rows that the user scrolled to stay.
    ui.key(KeyCode::Char('g'));
    wheel(&mut ui, 5);
    resize_and_draw(&mut ui, 140, 20);
    assert_eq!(planner_rows(&ui).first(), Some(&5));
    // A window with no room for any row doesn't lose the place.
    ui.key(KeyCode::Char('G'));
    resize_and_draw(&mut ui, 140, 5);
    resize_and_draw(&mut ui, 140, 20);
    assert!(planner_rows(&ui).contains(&39), "{}", ui.screen());
}

/// The pane that had the focus is under the planner, and doesn't matter.
#[test]
fn the_menu_of_the_planner_opens_below_the_selected_row() {
    let s = Scratch::new();
    let mut ui = open_long_planner(&s, 40);
    for focus in [Focus::History, Focus::Detail, Focus::Sidebar] {
        ui.app.focus = focus;
        ui.key(KeyCode::Char('g'));
        for (down, scroll) in [(0, 0), (12, 0), (3, 10), (20, 0)] {
            for _ in 0..down {
                ui.key(KeyCode::Char('j'));
            }
            wheel(&mut ui, scroll);
            let selected = ui.app.planner.as_ref().expect("the planner").selected;
            let row = ui.find_hit(|t| *t == Target::PlannerRow(selected));
            ui.key(KeyCode::Char('.'));
            let menu = top_menu(&ui).area;
            // Near the bottom, the menu is as far down as it fits.
            let below = (row.y + 1).min(36 - menu.height - 1);
            assert_eq!((menu.x, menu.y), (row.x + 4, below), "{}", ui.screen());
            ui.key(KeyCode::Esc);
        }
    }
}

/// The items of the open menu, or the rows of the open dialog, that are
/// on the screen.
fn overlay_rows(ui: &Ui) -> Vec<usize> {
    ui.app
        .hits
        .iter()
        .filter_map(|(_, t)| match t {
            Target::MenuItem(i) | Target::Checkbox(i) => Some(*i),
            _ => None,
        })
        .collect()
}

#[test]
fn the_wheel_scrolls_the_help_past_the_selection() {
    let s = repo_with_change();
    let mut ui = Ui::open(&s);
    ui.wait_loaded(2);
    resize_and_draw(&mut ui, 100, 16);
    ui.key(KeyCode::Char('?'));
    let all = top_menu(&ui).items.len();
    let n = overlay_rows(&ui).len();
    assert!(n < all, "{}", ui.screen());
    wheel(&mut ui, 4);
    assert_eq!(overlay_rows(&ui), (4..4 + n).collect::<Vec<_>>());
    wheel(&mut ui, 200);
    assert_eq!(overlay_rows(&ui), (all - n..all).collect::<Vec<_>>());
    wheel(&mut ui, -1);
    assert_eq!(
        overlay_rows(&ui),
        (all - 1 - n..all - 1).collect::<Vec<_>>()
    );
    assert_eq!(top_menu(&ui).selected, 0);
    ui.key(KeyCode::Char('j'));
    let selected = top_menu(&ui).selected;
    assert!(overlay_rows(&ui).contains(&selected), "{}", ui.screen());
}

/// A menu that opens with an item far down selected shows it, and the
/// wheel can leave it.
#[test]
fn a_menu_opens_with_its_selected_item_on_the_screen() {
    let s = repo_with_change();
    let mut ui = Ui::open(&s);
    ui.wait_loaded(2);
    resize_and_draw(&mut ui, 100, 8);
    ui.app.set_theme(Theme::list().last().expect("a theme").0);
    ui.run_cmd(Cmd::ChooseTheme);
    ui.draw();
    let last = top_menu(&ui).items.len() - 1;
    assert_eq!(top_menu(&ui).selected, last);
    assert!(overlay_rows(&ui).contains(&last), "{}", ui.screen());
    wheel(&mut ui, -60);
    assert_eq!(overlay_rows(&ui).first(), Some(&0));
    let item = ui.find_hit(|t| *t == Target::MenuItem(1));
    assert!(
        ui.screen()
            .lines()
            .nth(usize::from(item.y))
            .is_some_and(|l| l.contains(&top_menu(&ui).items[1].label)),
        "{}",
        ui.screen()
    );
}

/// A key can open the submenu of an item that the wheel scrolled away.
/// The submenu goes beside the item, so that comes back.
#[test]
fn a_submenu_brings_its_item_back() {
    let s = two_commits();
    let mut ui = Ui::open(&s);
    ui.wait_loaded(2);
    ui.select_commit(1);
    resize_and_draw(&mut ui, 100, 10);
    ui.key(KeyCode::Char('.'));
    let item = top_menu(&ui)
        .items
        .iter()
        .position(|a| matches!(a.cmd, Cmd::Submenu { .. }))
        .expect("the branch's submenu");
    for lines in [-60, 60] {
        wheel(&mut ui, lines);
        let hidden = !overlay_rows(&ui).contains(&item);
        ui.key(KeyCode::Char('B'));
        assert!(top_menu(&ui).submenu, "{}", ui.screen());
        ui.key(KeyCode::Esc);
        assert!(overlay_rows(&ui).contains(&item), "{}", ui.screen());
        if hidden {
            return;
        }
    }
    panic!("the item was never scrolled away\n{}", ui.screen());
}

/// A repository with a lot of remotes, which are only names.
fn many_remotes(n: usize) -> Scratch {
    let s = repo_with_change();
    for i in 0..n {
        let name = format!("remote{i:02}");
        s.sh(&["remote", "add", &name, "nowhere"]);
    }
    s
}

#[test]
fn the_wheel_scrolls_the_remotes_of_the_fetch_dialog() {
    let s = many_remotes(12);
    let mut ui = Ui::open(&s);
    ui.wait_loaded(2);
    resize_and_draw(&mut ui, 100, 16);
    ui.run_cmd(Cmd::Fetch);
    ui.draw();
    // The prune box, row 12, is always there.
    let shown = |from: usize| (from..from + 7).chain([12]).collect::<Vec<_>>();
    assert_eq!(overlay_rows(&ui), shown(0), "{}", ui.screen());
    wheel(&mut ui, 2);
    assert_eq!(overlay_rows(&ui), shown(2));
    wheel(&mut ui, 30);
    assert_eq!(overlay_rows(&ui), shown(5));
    wheel(&mut ui, -1);
    assert_eq!(overlay_rows(&ui), shown(4));
    ui.key(KeyCode::Char('j'));
    assert_eq!(overlay_rows(&ui), shown(1));
    // The row that a click checks is the one under the mouse.
    wheel(&mut ui, 30);
    let row = ui.find_hit(|t| *t == Target::Checkbox(11));
    ui.click(MouseButton::Left, row);
    let (remotes, _) = fetch_dialog(&ui);
    let off: Vec<_> = remotes.iter().filter(|(_, on)| !on).collect();
    assert_eq!(off, [&("remote11".to_string(), false)]);
    assert_eq!(overlay_rows(&ui), shown(5));
}

#[test]
fn the_wheel_scrolls_the_remotes_of_the_push_dialog() {
    let s = many_remotes(12);
    let mut ui = Ui::open(&s);
    ui.wait_loaded(2);
    resize_and_draw(&mut ui, 100, 16);
    open_push_dialog(&mut ui);
    // "All remotes" is row 12, and the two boxes come after it.
    let shown = |from: usize| (from..from + 6).chain([13, 14]).collect::<Vec<_>>();
    assert_eq!(overlay_rows(&ui), shown(0), "{}", ui.screen());
    wheel(&mut ui, 30);
    assert_eq!(overlay_rows(&ui), shown(7));
    wheel(&mut ui, -1);
    assert_eq!(overlay_rows(&ui), shown(6));
    // From the first row, `k` goes to the last box, which is always there,
    // and then up into the list, whose last row comes into view.
    ui.key(KeyCode::Char('k'));
    assert_eq!(push_dialog(&ui).3, 14);
    assert_eq!(overlay_rows(&ui), shown(6));
    for _ in 0..3 {
        ui.key(KeyCode::Char('k'));
    }
    assert_eq!(push_dialog(&ui).3, 11);
    assert_eq!(overlay_rows(&ui), shown(7));
}

/// The commands of the palette that are on the screen, as their labels.
fn palette_rows(ui: &Ui) -> Vec<String> {
    let Some(Overlay::Palette { items, .. }) = ui.app.overlays.last() else {
        panic!("the palette isn't open\n{}", ui.screen());
    };
    ui.app
        .hits
        .iter()
        .filter_map(|(_, t)| match t {
            Target::PaletteItem(i) => Some(items[*i].label.clone()),
            _ => None,
        })
        .collect()
}

#[test]
fn the_wheel_scrolls_the_palette() {
    let s = repo_with_change();
    let mut ui = Ui::open(&s);
    ui.wait_loaded(2);
    ui.key_with(KeyCode::Char('p'), KeyModifiers::CONTROL);
    let before = palette_rows(&ui);
    assert_eq!(before.len(), 16, "{}", ui.screen());
    wheel(&mut ui, 3);
    assert_eq!(palette_rows(&ui)[..13], before[3..]);
    // Typing starts at the best match again.
    wheel(&mut ui, 60);
    ui.type_text("e");
    let first = palette_rows(&ui).remove(0);
    ui.key(KeyCode::Down);
    ui.key(KeyCode::Up);
    assert_eq!(palette_rows(&ui)[0], first);
    wheel(&mut ui, 3);
    assert_ne!(palette_rows(&ui)[0], first);
    ui.key(KeyCode::Up);
    assert_eq!(palette_rows(&ui)[0], first);
}

/// Check the top dialog or menu as it's drawn now: it leaves the cells
/// around its frame alone, its border is whole, and everything in it that
/// can be clicked is inside the border, apart from other rows.
fn check_frame(ui: &mut Ui, what: &str) {
    let (w, h) = ui.app.size;
    let at = format!("{what} at {w}x{h}");
    let r = ui.find_hit(|t| *t == Target::Overlay);
    let with = ui.term.backend().buffer().clone();
    let screen = ui.screen();
    for (x, y, want) in [
        (r.x, r.y, "╭"),
        (r.right() - 1, r.y, "╮"),
        (r.x, r.bottom() - 1, "╰"),
        (r.right() - 1, r.bottom() - 1, "╯"),
    ] {
        assert_eq!(with[(x, y)].symbol(), want, "{at}\n{screen}");
    }
    for x in r.x + 1..r.right() - 1 {
        assert_eq!(with[(x, r.bottom() - 1)].symbol(), "─", "{at}\n{screen}");
    }
    for y in r.y + 1..r.bottom() - 1 {
        for x in [r.x, r.right() - 1] {
            assert_eq!(with[(x, y)].symbol(), "│", "{at}\n{screen}");
        }
    }
    let mut rows = HashSet::new();
    for (hit, t) in &ui.app.hits {
        if *t == Target::Overlay {
            continue;
        }
        assert!(
            hit.x > r.x && hit.right() < r.right() && hit.y > r.y && hit.bottom() < r.bottom(),
            "{t:?} is outside the frame, {at}\n{screen}"
        );
        if !matches!(t, Target::Button(_)) {
            assert!(rows.insert(hit.y), "two rows at {}, {at}\n{screen}", hit.y);
        }
    }
    for (hit, t) in &ui.app.hits {
        if matches!(t, Target::Button(_)) {
            assert!(!rows.contains(&hit.y), "{t:?} is on a row, {at}\n{screen}");
        }
    }
    // Draw the frame without the dialog, to compare what's around it.
    let overlay = ui.app.overlays.pop().expect("a dialog");
    ui.draw();
    let without = ui.term.backend().buffer().clone();
    ui.app.overlays.push(overlay);
    ui.draw();
    for y in 0..h {
        for x in 0..w {
            let inside = x >= r.x && x < r.right() && y >= r.y && y < r.bottom();
            assert!(
                inside || with[(x, y)].symbol() == without[(x, y)].symbol(),
                "drew outside the frame at {x}, {y}, {at}\n{screen}"
            );
        }
    }
}

/// Every row of the lists in dialogs and menus can be reached and seen in
/// a small window, and nothing is drawn or clicked outside their frames.
#[test]
fn dialogs_with_lists_fit_in_small_windows() {
    let s = many_remotes(4);
    let mut ui = Ui::open(&s);
    ui.wait_loaded(2);
    type Open = fn(&mut Ui);
    let dialogs: [(&str, Open); 5] = [
        ("the palette", |ui| ui.run_cmd(Cmd::Palette)),
        ("the help", |ui| ui.run_cmd(Cmd::Help)),
        ("the fetch dialog", |ui| ui.run_cmd(Cmd::Fetch)),
        ("the fetch dialog for one remote", |ui| {
            ui.run_cmd(Cmd::FetchRemote("remote00".into()));
        }),
        ("the push dialog", open_push_dialog),
    ];
    for (what, open) in dialogs {
        resize_and_draw(&mut ui, 140, 36);
        open(&mut ui);
        ui.draw();
        let list_len = |ui: &Ui| match ui.app.overlays.last() {
            Some(Overlay::Menu(m)) => m.items.len(),
            Some(Overlay::Fetch(d)) => d.rows(),
            Some(Overlay::Push(d)) => d.rows(),
            Some(Overlay::Palette { items, .. }) => items.len(),
            _ => panic!("{what} isn't open"),
        };
        let selected = |ui: &Ui| match ui.app.overlays.last() {
            Some(Overlay::Menu(m)) => Target::MenuItem(m.selected),
            Some(Overlay::Fetch(d)) => Target::Checkbox(d.selected),
            Some(Overlay::Push(d)) => Target::Checkbox(d.selected),
            Some(Overlay::Palette {
                items, selected, ..
            }) => Target::PaletteItem(palette_filter(items, "")[*selected]),
            _ => panic!("{what} isn't open"),
        };
        for w in [140, 60, 30, 20, 12] {
            for h in (5..24).rev() {
                resize_and_draw(&mut ui, w, h);
                check_frame(&mut ui, what);
                for _ in 0..list_len(&ui) {
                    ui.key(KeyCode::Down);
                    let row = selected(&ui);
                    assert!(
                        ui.app.hits.iter().any(|(_, t)| *t == row),
                        "{row:?} isn't on the screen, {what} at {w}x{h}\n{}",
                        ui.screen()
                    );
                }
                check_frame(&mut ui, what);
                for _ in 0..list_len(&ui) {
                    ui.key(KeyCode::Up);
                }
            }
        }
        // Smaller windows have no room for the list, but draw all the same.
        for h in 1..5 {
            resize_and_draw(&mut ui, 20, h);
        }
        ui.key(KeyCode::Esc);
        assert!(ui.app.overlays.is_empty());
    }
}

/// Start an operation that runs until the returned sender is used.
fn start_slow_op(ui: &mut Ui) -> tokio::sync::oneshot::Sender<()> {
    let (done, wait) = tokio::sync::oneshot::channel::<()>();
    ui.app
        .spawn_op("Slow fetch", After::Nothing, |_, _| async move {
            let _ = wait.await;
            Ok(String::new())
        });
    done
}

/// Check that the app just refused to start an operation, and let the one
/// that is running finish.
fn refused_then_done(ui: &mut Ui, done: tokio::sync::oneshot::Sender<()>) {
    let status = ui.app.status.as_ref().map(|(s, ..)| s.as_str());
    assert_eq!(
        status,
        Some("Please wait: Slow fetch is still running"),
        "{}",
        ui.screen()
    );
    done.send(()).expect("the operation is running");
    ui.settle();
}

#[test]
fn the_planner_stays_open_while_another_operation_runs() {
    let s = repo_with_change();
    let mut ui = open_planner(&s);
    let done = start_slow_op(&mut ui);
    ui.key(KeyCode::Char('d'));
    ui.key(KeyCode::Enter);
    let rows = &ui.app.planner.as_ref().expect("the planner").rows;
    assert_eq!(rows[0].action, PlanAction::Drop);
    refused_then_done(&mut ui, done);

    ui.key(KeyCode::Enter);
    assert!(ui.app.planner.is_none());
    ui.settle();
    assert!(ui.app.overlays.is_empty(), "{}", ui.screen());
    assert_eq!(s.log(), ["Add a fourth note", "Add notes"]);
}

#[test]
fn the_message_editor_stays_open_while_another_operation_runs() {
    let s = repo_with_change();
    s.sh(&["reset", "-q", "--hard"]);
    let mut ui = Ui::open(&s);
    ui.wait_loaded(2);
    ui.select_commit(1);
    ui.dot('r');
    ui.wait("the message editor", |u| u.app.edit.is_some());
    ui.type_text("!");
    let done = start_slow_op(&mut ui);
    ui.key_with(KeyCode::Enter, KeyModifiers::CONTROL);
    assert_eq!(edit_text(&ui), "Add a fourth note!");
    refused_then_done(&mut ui, done);

    // The button does the same as the key. The status bar has to clear
    // before the button is back.
    let done = start_slow_op(&mut ui);
    ui.app.status = None;
    ui.draw();
    let save = ui.find_hit(|t| *t == Target::Button(Cmd::SubmitInput));
    ui.click(MouseButton::Left, save);
    assert_eq!(edit_text(&ui), "Add a fourth note!");
    refused_then_done(&mut ui, done);

    ui.key_with(KeyCode::Enter, KeyModifiers::CONTROL);
    assert!(ui.app.edit.is_none());
    ui.settle();
    assert_eq!(s.log(), ["Add a fourth note!", "Add notes"]);
}

/// The editor of a split has the keys too, so it stays open rather than
/// going back to the picks.
#[test]
fn the_split_editor_stays_open_while_another_operation_runs() {
    let s = repo_to_split("Change things");
    let mut ui = start_split(&s);
    ui.app.detail_move_to(file_row(&ui, "b.txt"), false);
    ui.key(KeyCode::Char(' '));
    ui.key(KeyCode::Char('b'));
    ui.type_text("Add b");
    let done = start_slow_op(&mut ui);
    ui.key_with(KeyCode::Enter, KeyModifiers::CONTROL);
    assert_eq!(edit_text(&ui), "Add b");
    refused_then_done(&mut ui, done);

    ui.key_with(KeyCode::Enter, KeyModifiers::CONTROL);
    ui.wait("the split to finish", |u| {
        u.app.split.is_none() && u.app.busy.is_none()
    });
    assert_eq!(s.log(), ["Later", "Change things", "Add b", "Base"]);
}

#[test]
fn dialogs_stay_open_while_another_operation_runs() {
    let s = Scratch::new();
    s.write("a.txt", "a\n");
    s.commit_all("Add a");
    let dir = tempfile::tempdir().expect("tempdir");
    let paths = bare_remotes(&s, &dir, &["lima", "origin"]);
    let mut ui = Ui::open(&s);
    ui.wait_loaded(1);
    let submit = |ui: &mut Ui| {
        let r = ui.find_hit(|t| *t == Target::Button(Cmd::SubmitInput));
        ui.click(MouseButton::Left, r);
    };

    // An input box, with the key and with the button.
    for by_mouse in [false, true] {
        let name = if by_mouse { "topic2" } else { "topic1" };
        ui.run_cmd(Cmd::NewBranch("HEAD".into()));
        ui.type_text(name);
        let enter = |ui: &mut Ui| {
            if by_mouse {
                submit(ui);
            } else {
                ui.key(KeyCode::Enter);
            }
        };
        let done = start_slow_op(&mut ui);
        enter(&mut ui);
        match ui.app.overlays.last() {
            Some(Overlay::Input(b)) => assert_eq!(b.text.text(), name),
            _ => panic!("no input\n{}", ui.screen()),
        }
        refused_then_done(&mut ui, done);
        enter(&mut ui);
        assert!(ui.app.overlays.is_empty(), "{}", ui.screen());
        ui.settle();
        assert_eq!(s.sh(&["branch", "--show-current"]).trim(), name);
    }

    // The push dialog.
    s.sh(&["checkout", "-q", "main"]);
    ui.wait("main", |u| {
        u.app
            .refs
            .current_branch()
            .is_some_and(|b| b.name == "main")
    });
    open_push_dialog(&mut ui);
    ui.key(KeyCode::Up);
    ui.key(KeyCode::Up);
    ui.key(KeyCode::Up);
    ui.key(KeyCode::Char(' '));
    let chosen = push_dialog(&ui);
    let done = start_slow_op(&mut ui);
    ui.key(KeyCode::Char('P'));
    assert_eq!(push_dialog(&ui), chosen);
    submit(&mut ui);
    assert_eq!(push_dialog(&ui), chosen);
    refused_then_done(&mut ui, done);
    ui.key(KeyCode::Char('P'));
    assert!(ui.app.overlays.is_empty(), "{}", ui.screen());
    ui.settle();
    let pushed: Vec<String> = paths.iter().map(|p| heads_of(&s, p)).collect();
    assert_eq!(pushed.concat(), "main\n", "{}", ui.screen());

    // The fetch dialog.
    ui.git('F');
    ui.key(KeyCode::Char(' '));
    let chosen = fetch_dialog(&ui);
    let done = start_slow_op(&mut ui);
    ui.key(KeyCode::Enter);
    assert_eq!(fetch_dialog(&ui), chosen);
    submit(&mut ui);
    assert_eq!(fetch_dialog(&ui), chosen);
    refused_then_done(&mut ui, done);
    ui.key(KeyCode::Enter);
    assert!(ui.app.overlays.is_empty(), "{}", ui.screen());
    ui.settle();

    // A question, which here comes from a name that was typed.
    ui.run_cmd(Cmd::SetUpstream("topic1".into()));
    match ui.app.overlays.last_mut() {
        Some(Overlay::Input(b)) => b.text.set_text("origin/new"),
        _ => panic!("no input\n{}", ui.screen()),
    }
    ui.key(KeyCode::Enter);
    let asks = |ui: &Ui| matches!(ui.app.overlays.last(), Some(Overlay::Confirm { .. }));
    assert!(asks(&ui), "{}", ui.screen());
    let done = start_slow_op(&mut ui);
    ui.key(KeyCode::Enter);
    assert!(asks(&ui), "{}", ui.screen());
    let yes = ui.find_hit(|t| matches!(t, Target::Button(Cmd::PushTo { .. })));
    ui.click(MouseButton::Left, yes);
    assert!(asks(&ui), "{}", ui.screen());
    refused_then_done(&mut ui, done);
    ui.click(MouseButton::Left, yes);
    assert!(ui.app.overlays.is_empty(), "{}", ui.screen());
    ui.settle();
    assert!(heads_of(&s, &paths[1]).contains("new\n"), "{}", ui.screen());
}

/// Dialogs that don't start an operation don't have to wait for one.
#[test]
fn settings_can_change_while_an_operation_runs() {
    let s = repo_with_change();
    let mut ui = open_planner(&s);
    let done = start_slow_op(&mut ui);
    ui.key(KeyCode::Char('r'));
    ui.wait("the message dialog", |u| {
        matches!(u.app.overlays.last(), Some(Overlay::Input(_)))
    });
    ui.type_text("!");
    ui.key_with(KeyCode::Enter, KeyModifiers::CONTROL);
    assert!(ui.app.overlays.is_empty(), "{}", ui.screen());
    ui.key(KeyCode::Esc);

    ui.run_cmd(Cmd::ChooseTabWidth);
    match ui.app.overlays.last_mut() {
        Some(Overlay::Input(b)) => b.text.set_text("7"),
        _ => panic!("no input\n{}", ui.screen()),
    }
    ui.key(KeyCode::Enter);
    assert!(ui.app.overlays.is_empty(), "{}", ui.screen());
    assert_eq!(ui.app.cfg.tab_width, 7);
    done.send(()).expect("the operation is running");
    ui.settle();
}

/// Close the message about an operation that failed.
fn close_error(ui: &mut Ui, what: &str) {
    match ui.app.overlays.last() {
        Some(Overlay::Message { title, .. }) => assert_eq!(title, &format!("{what} failed")),
        _ => panic!("no error\n{}", ui.screen()),
    }
    ui.key(KeyCode::Enter);
}

fn input_text(ui: &Ui) -> String {
    match ui.app.overlays.last() {
        Some(Overlay::Input(b)) => b.text.text(),
        _ => panic!("no input\n{}", ui.screen()),
    }
}

#[test]
fn a_plan_opens_again_when_its_rebase_fails() {
    let s = four_commits();
    slow_hook(&s, "pre-rebase", "exit 1");
    let mut ui = Ui::open(&s);
    ui.wait_loaded(4);
    let oldest = ui.app.history.commits[2].id;
    let open = |ui: &mut Ui| {
        ui.run_cmd(Cmd::Planner(oldest));
        ui.wait("the planner", |u| u.app.planner.is_some());
    };
    open(&mut ui);
    ui.key(KeyCode::Char('j'));
    ui.key(KeyCode::Char('d'));
    ui.key(KeyCode::Enter);
    assert!(ui.app.planner.is_none());
    s.write(".git/go", "");
    ui.settle();
    close_error(&mut ui, "Rebase");
    let dropped = |ui: &Ui| {
        let p = ui.app.planner.as_ref().expect("the planner");
        assert_eq!(p.selected, 1);
        p.rows[1].action == PlanAction::Drop
    };
    assert!(dropped(&ui));

    // While a message is being edited, the plan waits.
    std::fs::remove_file(s.file(".git/go")).expect("remove");
    ui.key(KeyCode::Enter);
    ui.select_commit(1);
    ui.dot('r');
    ui.wait("the editor", |u| u.app.edit.is_some());
    ui.type_text("!");
    s.write(".git/go", "");
    ui.settle();
    close_error(&mut ui, "Rebase");
    assert!(ui.app.planner.is_none() && ui.app.edit.is_some());
    ui.key(KeyCode::Esc);
    assert!(dropped(&ui));

    // It's gone once it ran.
    std::fs::remove_file(s.file(".git/hooks/pre-rebase")).expect("remove");
    ui.key(KeyCode::Enter);
    ui.settle();
    assert!(ui.app.planner.is_none(), "{}", ui.screen());
    assert_eq!(s.log().len(), 3);
}

#[test]
fn a_message_opens_again_when_its_rebase_fails() {
    let s = four_commits();
    slow_hook(&s, "pre-rebase", "exit 1");
    let mut ui = Ui::open(&s);
    ui.wait_loaded(4);
    ui.select_commit(2);
    ui.dot('r');
    ui.wait("the editor", |u| u.app.edit.is_some());
    ui.type_text("!");
    let text = ui.app.edit.as_ref().expect("edit").input.text.text();
    ui.key_with(KeyCode::Enter, KeyModifiers::CONTROL);
    assert!(ui.app.edit.is_none());
    s.write(".git/go", "");
    ui.settle();
    close_error(&mut ui, "Reword");
    let edit = ui.app.edit.as_ref().expect("the editor");
    assert_eq!(edit.input.text.text(), text);

    // When another commit is on the screen by then, it's in a dialog.
    std::fs::remove_file(s.file(".git/go")).expect("remove");
    ui.key_with(KeyCode::Enter, KeyModifiers::CONTROL);
    ui.select_commit(1);
    s.write(".git/go", "");
    ui.settle();
    close_error(&mut ui, "Reword");
    assert!(ui.app.edit.is_none());
    assert_eq!(input_text(&ui), text);
    std::fs::remove_file(s.file(".git/hooks/pre-rebase")).expect("remove");
    ui.key_with(KeyCode::Enter, KeyModifiers::CONTROL);
    ui.settle();
    assert!(ui.app.overlays.is_empty(), "{}", ui.screen());
    assert_eq!(s.log()[1], text);
}

#[test]
fn a_name_that_is_taken_can_be_changed() {
    let s = repo_with_change();
    s.sh(&["branch", "topic"]);
    let mut ui = Ui::open(&s);
    ui.wait_loaded(2);
    ui.run_cmd(Cmd::NewBranch("HEAD".into()));
    ui.type_text("topic");
    ui.key(KeyCode::Enter);
    assert!(ui.app.overlays.is_empty());
    // A dialog that opens meanwhile stays on top of it.
    ui.run_cmd(Cmd::ChooseTabWidth);
    ui.settle();
    close_error(&mut ui, "New branch");
    assert_ne!(input_text(&ui), "topic");
    ui.key(KeyCode::Esc);
    assert_eq!(input_text(&ui), "topic");
    ui.type_text("2");
    ui.key(KeyCode::Enter);
    ui.settle();
    assert!(ui.app.overlays.is_empty(), "{}", ui.screen());
    assert_eq!(s.sh(&["branch", "--show-current"]).trim(), "topic2");
}

/// A command that can't start keeps the selection it was for, and the
/// edit that it would have ended.
#[test]
fn selections_stay_while_another_operation_runs() {
    let s = four_commits();
    s.write("one.txt", "1\n2\n");
    let mut ui = Ui::open(&s);
    ui.wait_loaded(4);
    ui.app.select_history(2);
    ui.key(KeyCode::Char('v'));
    ui.key(KeyCode::Char('j'));
    let done = start_slow_op(&mut ui);
    ui.dot('f');
    assert_eq!(ui.app.history.marked_rows(), [2, 3], "{}", ui.screen());
    refused_then_done(&mut ui, done);
    ui.key(KeyCode::Esc);

    // Lines of a diff.
    ui.app.select_history(0);
    ui.wait("the changes", |u| {
        u.app
            .detail
            .rows
            .iter()
            .any(|r| matches!(r, Row::Line { .. }))
    });
    ui.key(KeyCode::Char('3'));
    let at = ui
        .app
        .detail
        .rows
        .iter()
        .position(|r| matches!(r, Row::Line { .. }))
        .expect("a line");
    ui.app.detail_move_to(at, false);
    ui.key(KeyCode::Char('v'));
    let anchor = ui.app.detail.anchor;
    assert!(anchor.is_some());
    let done = start_slow_op(&mut ui);
    ui.dot(' ');
    assert_eq!(ui.app.detail.anchor, anchor, "{}", ui.screen());
    refused_then_done(&mut ui, done);
}

/// Continuing ends the edit of a commit's contents, but not if it can't
/// start. The next commit would lose the old one's author.
#[test]
fn an_edit_goes_on_while_another_operation_runs() {
    let s = four_commits();
    let mut ui = Ui::open(&s);
    ui.wait_loaded(4);
    ui.select_commit(2);
    ui.dot('E');
    ui.settle();
    ui.wait("the edit", |u| u.app.editing.is_some());
    // The message box keeps the focus too.
    let done = start_slow_op(&mut ui);
    ui.app.status = None;
    ui.key_with(KeyCode::Enter, KeyModifiers::CONTROL);
    ui.wait("the refusal", |u| u.app.status.is_some());
    assert_eq!(ui.app.focus, Focus::Message);
    ui.run_cmd(Cmd::ContinueOp);
    assert!(ui.app.editing.is_some());
    ui.run_cmd(Cmd::SkipOp);
    assert!(ui.app.editing.is_some());
    refused_then_done(&mut ui, done);
}

#[test]
fn stages_selected_lines_and_discards_a_file() {
    let s = Scratch::new();
    s.write("f.txt", "1\n2\n3\n4\n5\n");
    s.commit_all("init");
    s.write("f.txt", "1\ntwo\nthree\n4\nfive\n");
    let mut ui = Ui::open(&s);
    ui.wait_loaded(1);
    ui.key(KeyCode::Char('3'));
    let line = |u: &Ui, text: &str| {
        let files = u.app.section_files(tergi::app::doc::Section::Unstaged);
        u.app
            .detail
            .rows
            .iter()
            .position(|r| matches!(r, Row::Line { file, hunk, line, .. } if files[*file].hunks[*hunk].lines[*line].text == text && files[*file].hunks[*hunk].lines[*line].new_no.is_some()))
            .expect("line")
    };
    // Select "+two" and "+three" with v and j, then stage them.
    let at = line(&ui, "two");
    ui.app.detail_move_to(at, false);
    ui.key(KeyCode::Char('v'));
    ui.key(KeyCode::Char('j'));
    ui.dot(' ');
    ui.settle();
    ui.wait("staged lines", |u| {
        u.screen().contains("Staged changes (1)")
    });
    assert_eq!(s.index("f.txt"), "1\n2\n3\ntwo\nthree\n4\n5\n");
    assert!(ui.app.overlays.is_empty(), "{}", ui.screen());

    // Side by side, the cursor row holds an old and a new line.
    ui.key(KeyCode::Char('t'));
    let at = ui.app.detail.rows.iter().position(|r| matches!(r, Row::Split { sec: tergi::app::doc::Section::Unstaged, left: Some(l), right: Some(r), .. } if l != r)).expect("a split row");
    ui.app.detail_move_to(at, false);
    ui.dot(' ');
    ui.settle();
    assert!(ui.app.overlays.is_empty(), "{}", ui.screen());
    assert_eq!(s.index("f.txt"), "1\n2\n3\ntwo\nthree\n4\nfive\n");

    // Discard asks first.
    ui.key(KeyCode::Char('t'));
    ui.wait("unstaged rows", |u| {
        u.app.detail.rows.iter().any(|r| {
            matches!(
                r,
                Row::File {
                    sec: tergi::app::doc::Section::Unstaged,
                    ..
                }
            )
        })
    });
    let at = ui
        .app
        .detail
        .rows
        .iter()
        .position(|r| {
            matches!(
                r,
                Row::File {
                    sec: tergi::app::doc::Section::Unstaged,
                    ..
                }
            )
        })
        .expect("file row");
    ui.app.detail_move_to(at, false);
    ui.dot('d');
    assert!(
        matches!(ui.app.overlays.last(), Some(Overlay::Confirm { .. })),
        "{}",
        ui.screen()
    );
    ui.key(KeyCode::Char('y'));
    ui.settle();
    assert_eq!(s.sh(&["diff", "--name-only"]).trim(), "");
}

/// `.S` stashes the file the cursor is in, from any row of it, and leaves
/// the other files alone.
#[test]
fn stashes_one_file_from_the_detail_pane() {
    let s = Scratch::new();
    s.write("a.txt", "a\n");
    s.write("b.txt", "b\n");
    s.commit_all("init");
    s.write("a.txt", "staged\n");
    s.sh(&["add", "a.txt"]);
    s.write("b.txt", "changed\n");
    s.write("new.txt", "new\n");
    let mut ui = Ui::open(&s);
    ui.wait_loaded(1);
    ui.key(KeyCode::Char('3'));
    let in_file = |u: &Ui, r: &Row, sec: Section, path: &str| matches!(r, Row::Hunk { sec: s, file, .. } if *s == sec && u.app.section_files(sec)[*file].path() == path);
    let at = ui
        .app
        .detail
        .rows
        .iter()
        .position(|r| in_file(&ui, r, Section::Unstaged, "b.txt"))
        .expect("the hunk of b.txt");
    ui.app.detail_move_to(at, false);
    ui.dot('S');
    assert!(
        matches!(ui.app.overlays.last(), Some(Overlay::Input(_))),
        "{}",
        ui.screen()
    );
    ui.type_text("just b");
    ui.key(KeyCode::Enter);
    ui.settle();
    assert_eq!(
        s.sh(&["stash", "list", "--format=%gs"]).trim(),
        "On main: just b"
    );
    assert_eq!(s.sh(&["stash", "show", "--name-only"]).trim(), "b.txt");
    assert_eq!(s.read("b.txt"), "b\n");
    assert_eq!(s.index("a.txt"), "staged\n");
    assert_eq!(s.read("new.txt"), "new\n");

    // An untracked file, with no message, is named after the file.
    ui.wait("the untracked file", |u| {
        u.app.section_files(Section::Untracked).len() == 1
    });
    let at = ui
        .app
        .detail
        .rows
        .iter()
        .position(|r| {
            matches!(
                r,
                Row::File {
                    sec: Section::Untracked,
                    ..
                }
            )
        })
        .expect("the untracked file");
    ui.app.detail_move_to(at, false);
    ui.dot('S');
    ui.key(KeyCode::Enter);
    ui.settle();
    assert!(!s.file("new.txt").exists());
    assert_eq!(
        s.sh(&["stash", "list", "--format=%gs"]).lines().next(),
        Some("On main: new.txt")
    );
    assert_eq!(s.index("a.txt"), "staged\n");
}

/// A stash shows up in the history on top of the commit it was made on,
/// without the commits that git keeps its staged changes and untracked
/// files in. Selecting it shows the stash and offers its actions.
#[test]
fn stashes_show_in_the_history() {
    let s = repo_with_change();
    s.write("new.txt", "new\n");
    s.sh(&["stash", "-q", "-u"]);
    let id = |rev: &str| {
        let hex = s.sh(&["rev-parse", rev]);
        tergi::git::ObjectId::from_hex(hex.trim().as_bytes()).expect("id")
    };
    let (stash, head) = (id("stash@{0}"), id("HEAD"));
    let mut ui = Ui::open(&s);
    ui.wait_loaded(3);
    let i = ui.app.history.index[&stash];
    assert_eq!(ui.app.history.commits[i].parents, [head]);
    assert!(ui.screen().contains("stash@{0}"), "{}", ui.screen());

    ui.app.select_history(i + 1);
    assert_eq!(ui.app.detail.source, Source::Stash(stash));
    ui.dot(' ');
    ui.settle();
    assert_eq!(s.read("notes.txt"), "one\n2\nthree\nfour\n");
    assert_eq!(s.read("new.txt"), "new\n");

    // Applying keeps the stash, and dropping it takes it out of the
    // history.
    ui.wait_loaded(3);
    ui.dot('d');
    assert!(
        matches!(ui.app.overlays.last(), Some(Overlay::Confirm { .. })),
        "{}",
        ui.screen()
    );
    ui.key(KeyCode::Char('y'));
    ui.settle();
    assert_eq!(s.sh(&["stash", "list"]), "");
    ui.wait_loaded(2);
}

#[test]
fn hidden_stashes_leave_the_history_and_stay_hidden() {
    let s = repo_with_change();
    s.sh(&["stash", "-q"]);
    s.write("notes.txt", "one\ntwo\nthree\nfive\n");
    s.sh(&["stash", "-q"]);
    let id = |rev: &str| {
        let hex = s.sh(&["rev-parse", rev]);
        tergi::git::ObjectId::from_hex(hex.trim().as_bytes()).expect("id")
    };
    let (older, newer) = (id("stash@{1}"), id("stash@{0}"));
    let dir = tempfile::tempdir().expect("tempdir");
    let store = dir.path().join("tergi").join("state.redb");
    let mut ui = Ui::open_with_store(&s, &store);
    ui.wait_loaded(4);

    // Hide the older stash from the sidebar.
    let row = ui
        .app
        .sidebar
        .rows
        .iter()
        .position(|r| matches!(r, SideRow::Stash(i) if ui.app.refs.stashes[*i].id == older))
        .expect("the stash in the sidebar");
    ui.app.focus = Focus::Sidebar;
    ui.app.sidebar_select(row);
    ui.dot('H');
    ui.wait("the walk without the older stash", |u| {
        !u.app.history.loading && u.app.history.commits.len() == 3
    });
    assert!(!ui.app.history.index.contains_key(&older));
    assert!(!ui.app.labels.contains_key(&older));
    assert!(ui.screen().contains("⊘"), "{}", ui.screen());

    // Hide the newer one from the history, where it is selected.
    ui.app.focus = Focus::History;
    let i = ui.app.history.index[&newer];
    ui.app.select_history(i + 1);
    ui.dot('H');
    ui.wait("the walk without stashes", |u| {
        !u.app.history.loading && u.app.history.commits.len() == 2
    });
    assert!(!ui.screen().contains("stash@{"), "{}", ui.screen());

    // A new stash moves the others to new names, but they stay hidden,
    // also on the next run.
    ui.finish_saving();
    drop(ui);
    s.write("notes.txt", "six\n");
    s.sh(&["stash", "-q"]);
    let newest = id("stash@{0}");
    let mut ui = Ui::open_with_store(&s, &store);
    ui.wait_loaded(3);
    assert!(ui.app.history.index.contains_key(&newest));
    assert_eq!(ui.app.hidden.stashes, HashSet::from([older, newer]));

    // Showing one brings it back with its new name.
    let row = ui
        .app
        .sidebar
        .rows
        .iter()
        .position(|r| matches!(r, SideRow::Stash(i) if ui.app.refs.stashes[*i].id == older))
        .expect("the stash in the sidebar");
    ui.app.focus = Focus::Sidebar;
    ui.app.sidebar_select(row);
    ui.dot('H');
    ui.wait("the walk with the older stash", |u| {
        !u.app.history.loading && u.app.history.commits.len() == 4
    });
    let labels: Vec<_> = ui.app.labels[&older]
        .iter()
        .map(|l| l.name.clone())
        .collect();
    assert_eq!(labels, ["stash@{2}"]);

    ui.palette("show all hidden");
    ui.wait("the walk with every stash", |u| {
        !u.app.history.loading && u.app.history.commits.len() == 5
    });
    assert!(ui.app.hidden.is_empty());
    ui.finish_saving();
    drop(ui);
    let ui = Ui::open_with_store(&s, &store);
    assert!(ui.app.hidden.is_empty());
}

/// Put the cursor on a row in the detail pane and press `.d`, which asks
/// before discarding.
fn ask_to_discard(ui: &mut Ui, row: impl Fn(&Ui, &Row) -> bool) {
    let at = ui
        .app
        .detail
        .rows
        .iter()
        .position(|r| row(ui, r))
        .expect("row in the detail pane");
    ui.app.detail_move_to(at, false);
    ui.dot('d');
    assert!(
        matches!(ui.app.overlays.last(), Some(Overlay::Confirm { .. })),
        "{}",
        ui.screen()
    );
}

#[test]
fn a_file_waiting_to_be_discarded_stays_the_same_file() {
    let s = Scratch::new();
    for f in ["a.txt", "b.txt", "c.txt"] {
        s.write(f, "old\n");
    }
    s.commit_all("init");
    s.write("b.txt", "new\n");
    s.write("c.txt", "new\n");
    let mut ui = Ui::open(&s);
    ui.wait_loaded(1);
    ui.key(KeyCode::Char('3'));
    ask_to_discard(
        &mut ui,
        |u, r| matches!(r, Row::File { sec: Section::Unstaged, file } if u.app.section_files(Section::Unstaged)[*file].path() == "c.txt"),
    );

    // While the dialog is open, a change shows up ahead of c.txt.
    s.write("a.txt", "new\n");
    ui.run_cmd(Cmd::Refresh);
    ui.wait("a.txt to show up", |u| {
        u.app.section_files(Section::Unstaged).len() == 3
    });
    ui.key(KeyCode::Char('y'));
    ui.settle();
    assert_eq!(s.sh(&["diff", "--name-only"]).trim(), "a.txt\nb.txt");
}

#[test]
fn discarding_a_section_spares_files_that_show_up_later() {
    let s = Scratch::new();
    s.write("base.txt", "base\n");
    s.commit_all("init");
    s.write("a.txt", "a\n");
    s.write("b.txt", "b\n");
    let mut ui = Ui::open(&s);
    ui.wait_loaded(1);
    ui.key(KeyCode::Char('3'));
    ask_to_discard(&mut ui, |_, r| *r == Row::Section(Section::Untracked));
    match ui.app.overlays.last() {
        Some(Overlay::Confirm { body, .. }) => {
            assert!(
                body.as_str().contains("a.txt and b.txt will be deleted"),
                "{body}"
            );
        }
        _ => panic!("no dialog\n{}", ui.screen()),
    }

    // A new file shows up while the dialog is open.
    s.write("c.txt", "c\n");
    ui.run_cmd(Cmd::Refresh);
    ui.wait("c.txt to show up", |u| {
        u.app.section_files(Section::Untracked).len() == 3
    });
    ui.key(KeyCode::Char('y'));
    ui.settle();
    assert_eq!(s.sh(&["status", "--porcelain"]).trim(), "?? c.txt");
}

#[test]
fn names_in_dialogs_are_drawn_like_code() {
    let s = Scratch::new();
    s.write("a.txt", "a\n");
    s.commit_all("init");
    s.sh(&["tag", "v1"]);
    let mut ui = Ui::open(&s);
    ui.wait_loaded(1);
    // Where `text`, which is ASCII, starts on screen.
    let at = |u: &Ui, text: &str| -> (u16, u16) {
        let buf = u.term.backend().buffer();
        let a = buf.area;
        let n = text.len() as u16;
        (a.top()..a.bottom())
            .flat_map(|y| (a.left()..=a.right().saturating_sub(n)).map(move |x| (x, y)))
            .find(|&(x, y)| {
                text.bytes()
                    .zip(x..)
                    .all(|(b, x)| buf[(x, y)].symbol().as_bytes() == [b])
            })
            .unwrap_or_else(|| panic!("no {text:?} on screen\n{}", u.screen()))
    };
    let fg = |u: &Ui, (x, y): (u16, u16), dx: u16| u.term.backend().buffer()[(x + dx, y)].fg;

    ui.run_cmd(Cmd::DeleteTag("v1".into()));
    ui.draw();
    let body = at(&ui, "Delete the tag v1?");
    let t = ui.app.theme.clone();
    assert_ne!(t.code(), t.fg);
    assert_eq!(fg(&ui, body, 0), t.fg);
    assert_eq!(fg(&ui, body, 14), t.fg);
    assert_eq!(fg(&ui, body, 15), t.code());
    assert_eq!(fg(&ui, body, 16), t.code());
    assert_eq!(fg(&ui, body, 17), t.fg);

    // The color comes from the theme of the moment, which can change
    // while the dialog is open.
    ui.app.theme = Theme::named("nord").expect("a theme");
    ui.draw();
    assert_ne!(ui.app.theme.code(), t.code());
    assert_eq!(fg(&ui, body, 15), ui.app.theme.code());
    ui.key(KeyCode::Char('n'));

    // Text boxes name what they're for the same way, in their dimmer hint.
    ui.run_cmd(Cmd::RenameBranch("main".into()));
    ui.draw();
    let hint = at(&ui, "New name for main");
    let t = ui.app.theme.clone();
    assert_eq!(fg(&ui, hint, 0), t.dim);
    assert_eq!(fg(&ui, hint, 13), t.code());
}

#[test]
fn a_hunk_waiting_to_be_discarded_stays_the_same_hunk() {
    let s = Scratch::new();
    let text = |changes: &[(usize, &str)]| {
        let mut lines: Vec<String> = (1..=30).map(|i| i.to_string()).collect();
        for &(n, t) in changes {
            lines[n - 1] = t.to_string();
        }
        lines.join("\n") + "\n"
    };
    s.write("f.txt", &text(&[]));
    s.commit_all("init");
    s.write("f.txt", &text(&[(15, "fifteen"), (28, "twenty-eight")]));
    let mut ui = Ui::open(&s);
    ui.wait_loaded(1);
    ui.key(KeyCode::Char('3'));
    ask_to_discard(&mut ui, |_, r| {
        matches!(
            r,
            Row::Hunk {
                sec: Section::Unstaged,
                hunk: 1,
                ..
            }
        )
    });

    // While the dialog is open, a new hunk shows up above it.
    s.write(
        "f.txt",
        &text(&[(2, "two"), (15, "fifteen"), (28, "twenty-eight")]),
    );
    ui.run_cmd(Cmd::Refresh);
    ui.wait("the new hunk", |u| {
        u.app
            .section_files(Section::Unstaged)
            .first()
            .is_some_and(|f| f.hunks.len() == 3)
    });
    ui.key(KeyCode::Char('y'));
    ui.settle();
    assert_eq!(s.read("f.txt"), text(&[(2, "two"), (15, "fifteen")]));
}

#[test]
fn resolves_a_conflict_and_continues_the_merge() {
    let s = Scratch::new();
    s.write("f.txt", "a\n");
    s.commit_all("init");
    s.sh(&["checkout", "-q", "-b", "other"]);
    s.write("f.txt", "theirs\n");
    s.commit_all("theirs");
    s.sh(&["checkout", "-q", "main"]);
    s.write("f.txt", "ours\n");
    s.commit_all("ours");
    let mut ui = Ui::open(&s);
    ui.wait_loaded(3);
    ui.run_cmd(Cmd::Merge("other".into()));
    ui.settle();
    // Git's message about the conflict is shown in a dialog.
    assert!(matches!(
        ui.app.overlays.last(),
        Some(Overlay::Message { .. })
    ));
    ui.key(KeyCode::Enter);
    ui.wait("the conflict", |u| {
        u.screen().contains("Merge conflicts (1)")
    });
    let screen = ui.screen();
    assert!(screen.contains("Merge in progress"), "{screen}");
    ui.key(KeyCode::Char('3'));
    let at = ui
        .app
        .detail
        .rows
        .iter()
        .position(|r| {
            matches!(
                r,
                Row::File {
                    sec: Section::Conflicted,
                    ..
                }
            )
        })
        .expect("the conflicted file");
    ui.app.detail_move_to(at, false);
    ui.dot('T');
    ui.settle();
    ui.wait("the resolution", |u| {
        u.screen().contains("Staged changes (1)")
    });
    assert_eq!(s.read("f.txt"), "theirs\n");
    // The banner's Continue button finishes the merge.
    let cont = ui.find_hit(|t| matches!(t, Target::Button(Cmd::ContinueOp)));
    ui.click(MouseButton::Left, cont);
    ui.settle();
    assert!(ui.app.overlays.is_empty(), "{}", ui.screen());
    ui.wait("the merge commit", |u| u.app.history.commits.len() == 4);
    let screen = ui.screen();
    assert!(!screen.contains("in progress"), "{screen}");
}

/// `git pull` starts its rebase without tergi's settings, so the comments
/// about the conflict start with `#`.
#[test]
fn continues_a_pull_that_stopped_to_rebase() {
    let s = Scratch::new();
    s.write("f.txt", "a\n");
    s.commit_all("init");
    s.sh(&["checkout", "-q", "-b", "upstream"]);
    s.write("f.txt", "theirs\n");
    s.commit_all("theirs");
    s.sh(&["checkout", "-q", "main"]);
    s.write("f.txt", "ours\n");
    s.commit_all("#42 ours");
    s.sh(&["branch", "-q", "--set-upstream-to=upstream"]);
    let mut ui = Ui::open(&s);
    ui.wait_loaded(3);
    ui.run_cmd(Cmd::Pull(PullMode::Rebase));
    ui.settle();
    assert!(matches!(
        ui.app.overlays.last(),
        Some(Overlay::Message { .. })
    ));
    ui.key(KeyCode::Enter);
    s.write("f.txt", "both\n");
    s.sh(&["add", "f.txt"]);
    ui.run_cmd(Cmd::ContinueOp);
    ui.settle();
    assert!(ui.app.overlays.is_empty(), "{}", ui.screen());
    assert_eq!(s.log(), ["#42 ours", "theirs", "init"]);
    assert_eq!(s.sh(&["log", "-1", "--format=%b"]).trim(), "");
}

#[test]
#[should_panic(expected = "the operation blew up")]
fn a_panic_in_the_background_reaches_the_caller() {
    let s = repo_with_change();
    let mut ui = Ui::open(&s);
    ui.wait_loaded(2);
    async fn explode() -> anyhow::Result<String> {
        panic!("the operation blew up")
    }
    ui.app.spawn_op("Explode", After::Nothing, |_, _| explode());
    ui.wait("the operation", |u| u.app.busy.is_none());
}

/// Make `n` empty commits on main in one go. Running git for each one
/// would be slow.
fn many_commits(s: &Scratch, n: usize) {
    use std::io::Write as _;
    let mut stream = String::new();
    for i in 1..=n {
        let msg = format!("Commit {i}\n");
        stream.push_str(&format!(
            "commit refs/heads/main\nmark :{i}\ncommitter Test User <test@example.com> {} +0000\ndata {}\n{msg}",
            1_700_000_000 + i,
            msg.len()
        ));
        if i > 1 {
            stream.push_str(&format!("from :{}\n", i - 1));
        }
        stream.push('\n');
    }
    let mut child = std::process::Command::new("git")
        .args(["fast-import", "--quiet"])
        .current_dir(s.path())
        .stdin(std::process::Stdio::piped())
        .spawn()
        .expect("run git fast-import");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(stream.as_bytes())
        .expect("write the stream");
    assert!(child.wait().expect("git fast-import").success());
}

#[test]
fn moving_the_selection_keeps_it_on_screen() {
    let s = Scratch::new();
    many_commits(&s, 60);
    let mut ui = Ui::open(&s);
    ui.wait_loaded(60);
    let visible = |u: &Ui| {
        let top = u.app.history.current_row() * usize::from(HISTORY_ROW_HEIGHT);
        let bottom = top + usize::from(HISTORY_ROW_HEIGHT);
        let scroll = u.app.history.scroll;
        top >= scroll && bottom <= scroll + usize::from(u.app.areas.history.height)
    };
    for key in [KeyCode::Char('G'), KeyCode::Char('g'), KeyCode::PageDown] {
        ui.key(key);
        assert!(
            visible(&ui),
            "row {} is off screen after {key:?}",
            ui.app.history.current_row()
        );
    }
    for _ in 0..30 {
        ui.key(KeyCode::Char('j'));
        assert!(
            visible(&ui),
            "row {} is off screen",
            ui.app.history.current_row()
        );
    }
}

#[test]
fn the_wheel_scrolls_the_history_one_row_at_a_time() {
    let s = Scratch::new();
    many_commits(&s, 60);
    let mut ui = Ui::open(&s);
    ui.wait_loaded(60);
    let a = ui.app.areas.history;
    ui.mouse(MouseEventKind::ScrollDown, a.x + 1, a.y + 1);
    assert_eq!(ui.app.history.scroll, 1);
    // Only the second row of the working directory entry is left, and the
    // newest commit starts right below it.
    let line = |u: &Ui, y: u16| {
        u.screen()
            .lines()
            .nth(usize::from(y))
            .unwrap_or("")
            .to_string()
    };
    assert!(line(&ui, a.y).contains("No changes"), "{}", ui.screen());
    assert!(line(&ui, a.y + 1).contains("Commit 60"), "{}", ui.screen());
    assert_eq!(ui.find_hit(|t| *t == Target::HistoryRow(0)).height, 1);
    ui.mouse(MouseEventKind::ScrollUp, a.x + 1, a.y + 1);
    assert_eq!(ui.app.history.scroll, 0);
    assert!(
        line(&ui, a.y).contains("Working directory"),
        "{}",
        ui.screen()
    );
}

#[test]
fn selection_follows_its_commit_through_a_reload() {
    let s = Scratch::new();
    many_commits(&s, 210);
    let mut ui = Ui::open(&s);
    ui.wait_loaded(210);
    // The walk sends the first 200 commits on their own. Select one near
    // the end of them, then add commits on top, so the next walk sends it
    // in its second batch.
    ui.app.select_history(199);
    let id = ui
        .app
        .history
        .selected_commit()
        .map(|c| c.id)
        .expect("a selected commit");
    for i in 0..5 {
        s.commit_all(&format!("New {i}"));
    }
    ui.run_cmd(Cmd::Refresh);

    // Between the batches, the selection may be missing, but it must never
    // be some other commit.
    let deadline = Instant::now() + Duration::from_secs(15);
    while ui.app.history.loading || ui.app.history.commits.len() != 215 {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for the reload"
        );
        if let Some(ev) = ui.next_event(Duration::from_millis(10)) {
            ui.handle(ev);
        }
        if let Some(c) = ui.app.history.selected_commit() {
            assert_eq!(c.id, id, "the selection moved to {}", c.summary);
        }
    }
    assert_eq!(ui.app.history.selected_commit().map(|c| c.id), Some(id));
    assert_eq!(ui.app.history.index.get(&id), Some(&203));
}

/// The walk's first batch has 200 commits, which is less than what the
/// list is scrolled to here.
#[test]
fn a_reload_keeps_the_history_scrolled() {
    let s = Scratch::new();
    many_commits(&s, 400);
    s.sh(&["branch", "old", "HEAD~300"]);
    let mut ui = Ui::open(&s);
    ui.wait_loaded(400);
    ui.app.select_history(300);
    ui.draw();
    let scroll = ui.app.history.scroll;
    assert!(scroll > 400, "{scroll}");

    s.sh(&["checkout", "-q", "old"]);
    ui.run_cmd(Cmd::Refresh);
    let deadline = Instant::now() + Duration::from_secs(15);
    while ui.app.history.loading || ui.app.history.head != ui.app.refs.head || !on_old(&ui) {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for the reload"
        );
        if let Some(ev) = ui.next_event(Duration::from_millis(10)) {
            ui.handle(ev);
            ui.draw();
        }
        assert_eq!(ui.app.history.scroll, scroll);
    }
    assert_eq!(ui.app.history.commits.len(), 400);

    fn on_old(ui: &Ui) -> bool {
        let branch = ui.app.refs.head_branch.as_ref();
        branch.is_some_and(|b| b == "old")
    }
}

/// Move the object of `commit` away, so that git can't read it. Returns
/// where it was and where it is now.
fn hide_object(s: &Scratch, commit: &str) -> (std::path::PathBuf, std::path::PathBuf) {
    let id = s.sh(&["rev-parse", commit]);
    let (dir, rest) = id.trim().split_at(2);
    let from = s.file(&format!(".git/objects/{dir}/{rest}"));
    let to = s.file(".git/hidden-object");
    std::fs::rename(&from, &to).expect("move the object away");
    (from, to)
}

#[test]
fn a_refresh_tries_a_failed_walk_again() {
    let s = four_commits();
    let (from, to) = hide_object(&s, "HEAD~2");
    let mut ui = Ui::open(&s);
    ui.wait("the walk to fail", |u| u.app.history.error.is_some());
    assert!(ui.screen().contains("Couldn't read the history"));
    // With the cause still there, it fails again, but not by itself.
    let walks = ui.app.history.generation.current();
    ui.git('r');
    ui.wait("the walk to fail again", |u| {
        u.app.history.generation.current() > walks && !u.app.history.loading
    });
    assert!(ui.app.history.error.is_some());
    let walks = ui.app.history.generation.current();
    let quiet = Instant::now() + Duration::from_millis(1500);
    while Instant::now() < quiet {
        if let Some(ev) = ui.next_event(Duration::from_millis(10)) {
            ui.handle(ev);
        }
    }
    assert_eq!(ui.app.history.generation.current(), walks);

    std::fs::rename(to, from).expect("put the object back");
    ui.git('r');
    ui.wait_loaded(4);
    assert_eq!(ui.app.history.error, None);
    assert!(!ui.screen().contains("Couldn't read the history"));
}

#[test]
fn a_refresh_during_a_walk_that_fails_tries_again() {
    let s = four_commits();
    let (from, to) = hide_object(&s, "HEAD~2");
    let mut ui = Ui::open(&s);
    // The next event, without handling it.
    let next = |ui: &mut Ui| {
        let ev = ui.next_event(Duration::from_secs(15));
        ev.expect("an event")
    };
    let failure = loop {
        match next(&mut ui) {
            ev @ AppEvent::HistoryError(..) => break ev,
            ev => ui.handle(ev),
        }
    };
    // As far as the app knows, the walk still runs while the refresh
    // comes in.
    std::fs::rename(to, from).expect("put the object back");
    ui.git('r');
    loop {
        let ev = next(&mut ui);
        let refs = matches!(ev, AppEvent::Refs(_));
        ui.handle(ev);
        if refs {
            break;
        }
    }
    assert!(ui.app.history.loading);
    ui.handle(failure);
    ui.wait_loaded(4);
    assert_eq!(ui.app.history.error, None);
}

/// With a commit-graph file, git prints commits before it gets to the one
/// it can't read. Trying again must not make them, or the error, go away
/// for a moment.
#[test]
fn trying_a_failed_walk_again_leaves_the_list_alone() {
    let s = Scratch::new();
    many_commits(&s, 300);
    s.sh(&["commit-graph", "write", "--reachable"]);
    // `git fast-import` writes a pack, and only loose objects can be moved
    // away one by one.
    let pack = s.sh(&["rev-parse", "--git-path", "objects/pack"]);
    unpack(&s, pack.trim());
    let (from, to) = hide_object(&s, "HEAD~250");
    let mut ui = Ui::open(&s);
    ui.wait("the walk to fail", |u| u.app.history.error.is_some());
    assert_eq!(ui.app.history.commits.len(), 200);
    ui.app.select_history(150);
    ui.draw();
    let (selected, scroll) = (ui.app.history.selected, ui.app.history.scroll);

    let walks = ui.app.history.generation.current();
    ui.git('r');
    let deadline = Instant::now() + Duration::from_secs(15);
    while ui.app.history.loading || ui.app.history.generation.current() == walks {
        assert!(Instant::now() < deadline, "timed out waiting for the walk");
        if let Some(ev) = ui.next_event(Duration::from_millis(10)) {
            ui.handle(ev);
        }
        let h = &ui.app.history;
        assert_eq!(h.commits.len(), 200);
        assert!(h.error.is_some());
        assert_eq!((h.selected_row(), h.scroll), (Some(150), scroll));
    }

    std::fs::rename(to, from).expect("put the object back");
    ui.git('r');
    ui.wait_loaded(300);
    assert_eq!(ui.app.history.error, None);
    assert_eq!(ui.app.history.selected, selected);
    assert_eq!(ui.app.history.scroll, scroll);
}

/// Turn the packs in the folder `dir` of `s` into loose objects.
fn unpack(s: &Scratch, dir: &str) {
    let packs = std::fs::read_dir(s.file(dir)).expect("the packs");
    let away = s.file(".git/packs");
    std::fs::rename(s.file(dir), &away).expect("move the packs away");
    std::fs::create_dir(s.file(dir)).expect("mkdir");
    for e in packs.flatten() {
        let name = e.file_name();
        if !name.to_string_lossy().ends_with(".pack") {
            continue;
        }
        let pack = std::fs::File::open(away.join(name)).expect("open the pack");
        let status = std::process::Command::new("git")
            .args(["unpack-objects", "-q"])
            .current_dir(s.path())
            .stdin(pack)
            .status()
            .expect("run git unpack-objects");
        assert!(status.success());
    }
}

#[test]
fn sidebar_selection_follows_its_branch_through_a_reload() {
    let s = repo_with_change();
    s.sh(&["branch", "b"]);
    s.sh(&["branch", "d"]);
    let mut ui = Ui::open(&s);
    ui.wait_loaded(2);
    let row_of =
        |u: &Ui, name: &str| {
            u.app.sidebar.rows.iter().position(
                |r| matches!(r, SideRow::Branch(i) if u.app.refs.branches[*i].name == name),
            )
        };
    let d = row_of(&ui, "d").expect("a row for d");
    ui.app.sidebar_select(d);

    // A new branch sorts in before d.
    s.sh(&["branch", "c"]);
    ui.run_cmd(Cmd::Refresh);
    ui.wait("the new branch", |u| row_of(u, "c").is_some());
    assert_eq!(Some(ui.app.sidebar.selected), row_of(&ui, "d"));
}

#[test]
fn hidden_branches_leave_the_history_and_stay_hidden() {
    let s = Scratch::new();
    let (side, _) = two_branches(&s);
    s.sh(&["update-ref", "refs/remotes/origin/side", "side"]);
    let dir = tempfile::tempdir().expect("tempdir");
    let store = dir.path().join("tergi").join("state.redb");
    let mut ui = Ui::open_with_store(&s, &store);
    ui.wait_loaded(3);
    let row_of = |u: &Ui, f: &dyn Fn(&Ui, &SideRow) -> bool| {
        u.app
            .sidebar
            .rows
            .iter()
            .position(|r| f(u, r))
            .expect("a row in the sidebar")
    };
    let side_row = |u: &Ui, r: &SideRow| matches!(r, SideRow::Branch(i) if u.app.refs.branches[*i].name == "side");
    let remote_row = |u: &Ui, r: &SideRow| matches!(r, SideRow::RemoteBranch(i) if u.app.refs.remote_branches[*i].name == "side");
    let hide = |ui: &mut Ui, f: &dyn Fn(&Ui, &SideRow) -> bool| {
        let row = row_of(ui, f);
        ui.app.focus = Focus::Sidebar;
        ui.app.sidebar_select(row);
        ui.dot('H');
    };

    // The remote branch still brings the commit in.
    hide(&mut ui, &side_row);
    ui.wait("the walk", |u| !u.app.history.loading);
    assert_eq!(ui.app.history.commits.len(), 3);
    let labels: Vec<_> = ui.app.labels[&side]
        .iter()
        .map(|l| l.name.clone())
        .collect();
    assert_eq!(labels, ["origin/side"]);

    hide(&mut ui, &remote_row);
    ui.wait("the walk without side", |u| {
        !u.app.history.loading && u.app.history.commits.len() == 2
    });
    assert!(!ui.app.history.index.contains_key(&side));
    assert!(!ui.app.labels.contains_key(&side));
    assert!(ui.screen().contains("⊘"), "{}", ui.screen());

    // The checked out branch can't be hidden.
    let main_row = row_of(
        &ui,
        &|u, r| matches!(r, SideRow::Branch(i) if u.app.refs.branches[*i].name == "main"),
    );
    ui.app.sidebar_select(main_row);
    let hide_main = ui
        .app
        .actions(Context::Sidebar)
        .into_iter()
        .find(|a| a.label == "Hide from history")
        .expect("the action");
    assert!(!hide_main.enabled);

    // The next run reads them back.
    ui.finish_saving();
    drop(ui);
    let mut ui = Ui::open_with_store(&s, &store);
    ui.wait_loaded(2);
    let want: HashSet<BString> = ["refs/heads/side", "refs/remotes/origin/side"]
        .into_iter()
        .map(BString::from)
        .collect();
    assert_eq!(ui.app.hidden.refs, want);

    // Showing one brings the commit back.
    hide(&mut ui, &side_row);
    ui.wait("the walk with side", |u| {
        !u.app.history.loading && u.app.history.commits.len() == 3
    });
    hide(&mut ui, &side_row);
    ui.wait("the walk without side", |u| {
        !u.app.history.loading && u.app.history.commits.len() == 2
    });

    ui.palette("show all hidden");
    ui.wait("the walk with everything", |u| {
        !u.app.history.loading && u.app.history.commits.len() == 3
    });
    assert!(ui.app.hidden.is_empty());
    ui.finish_saving();
    drop(ui);
    let ui = Ui::open_with_store(&s, &store);
    assert!(ui.app.hidden.is_empty());
}

/// "caf\xe9" and "caf\xff" both show up as "caf\u{fffd}", so the sidebar
/// has to keep the bytes to act on the right branch or remote.
#[test]
fn branches_and_remotes_whose_names_are_not_utf8() {
    let s = Scratch::new();
    if !s.allow_non_utf8_refs() {
        return;
    }
    write_change(&s);
    s.sh_bytes(&[b"branch", b"caf\xe9"]);
    s.sh_bytes(&[b"branch", b"caf\xff"]);
    for remote in [&b"r\xe9"[..], b"r\xff"] {
        s.sh_bytes(&[b"remote", b"add", remote, b"/nowhere"]);
        let r = [b"refs/remotes/", remote, b"/main"].concat();
        s.sh_bytes(&[b"update-ref", &r, b"HEAD"]);
    }
    let mut ui = Ui::open(&s);
    ui.wait_loaded(2);
    assert!(ui.screen().contains("caf\u{fffd}"), "{}", ui.screen());

    let row_of = |u: &Ui, f: &dyn Fn(&SideRow) -> bool| {
        u.app
            .sidebar
            .rows
            .iter()
            .position(f)
            .expect("a row in the sidebar")
    };
    let row = row_of(
        &ui,
        &|r| matches!(r, SideRow::Branch(i) if ui.app.refs.branches[*i].name == b"caf\xff".as_slice()),
    );
    ui.click(
        MouseButton::Left,
        ui.find_hit(|t| *t == Target::SidebarRow(row)),
    );
    ui.dot(' ');
    ui.settle();
    assert_eq!(
        s.sh_bytes(&[b"symbolic-ref", b"HEAD"]),
        b"refs/heads/caf\xff\n"
    );

    let remote_rows = |u: &Ui| {
        u.app
            .sidebar
            .rows
            .iter()
            .filter(|r| matches!(r, SideRow::RemoteBranch(_)))
            .count()
    };
    assert_eq!(remote_rows(&ui), 2);
    let row = row_of(&ui, &|r| *r == SideRow::Remote(b"r\xe9".into()));
    ui.click(
        MouseButton::Left,
        ui.find_hit(|t| *t == Target::SidebarRow(row)),
    );
    assert_eq!(remote_rows(&ui), 1);
}

/// Choose Delete on the branch `name` in the sidebar, and answer yes to
/// the question it asks first.
fn delete_branch(ui: &mut Ui, name: &str) {
    let row = ui
        .app
        .sidebar
        .rows
        .iter()
        .position(|r| matches!(r, SideRow::Branch(i) if ui.app.refs.branches[*i].name == name))
        .expect("a row for the branch");
    ui.app.focus = Focus::Sidebar;
    ui.app.sidebar_select(row);
    ui.dot('d');
    assert_eq!(question(ui), Some("Delete branch?"), "{}", ui.screen());
    ui.key(KeyCode::Char('y'));
}

/// The title of the dialog on top, if it asks something.
fn question(ui: &Ui) -> Option<&str> {
    match ui.app.overlays.last() {
        Some(Overlay::Confirm { title, .. }) => Some(title),
        _ => None,
    }
}

fn status_text(ui: &Ui) -> Option<&str> {
    ui.app.status.as_ref().map(|s| s.0.as_str())
}

fn has_branch(s: &Scratch, name: &str) -> bool {
    !s.sh(&["branch", "--list", name]).is_empty()
}

#[test]
fn deleting_a_merged_branch_asks_once() {
    let s = Scratch::new();
    two_branches(&s);
    s.sh(&["branch", "merged", "main~"]);
    let mut ui = Ui::open(&s);
    ui.wait_loaded(3);
    delete_branch(&mut ui, "merged");
    ui.settle();
    assert!(ui.app.overlays.is_empty(), "{}", ui.screen());
    assert_eq!(status_text(&ui), Some("Deleted merged"));
    assert!(!has_branch(&s, "merged"));
}

#[test]
fn deleting_an_unmerged_branch_asks_again() {
    let s = Scratch::new();
    two_branches(&s);
    let mut ui = Ui::open(&s);
    ui.wait_loaded(3);
    let ask_twice = |ui: &mut Ui| {
        delete_branch(ui, "side");
        ui.settle();
        assert_eq!(
            question(ui),
            Some("Delete unmerged branch?"),
            "{}",
            ui.screen()
        );
        let screen = ui.screen();
        assert!(screen.contains("side isn't fully merged."), "{screen}");
        assert!(screen.contains("Delete anyway (y)"), "{screen}");
        assert_eq!(
            status_text(ui),
            Some("side isn't fully merged, so it wasn't deleted")
        );
        // git refusing isn't a failure, so the tab doesn't say so.
        assert_eq!(ui.app.finished, None);
    };

    // Saying no to the second question keeps the branch.
    ask_twice(&mut ui);
    ui.key(KeyCode::Char('n'));
    assert!(ui.app.overlays.is_empty(), "{}", ui.screen());
    ui.settle();
    assert!(has_branch(&s, "side"));

    // Saying yes deletes it.
    ask_twice(&mut ui);
    ui.key(KeyCode::Char('y'));
    assert!(ui.app.overlays.is_empty(), "{}", ui.screen());
    ui.settle();
    assert!(ui.app.overlays.is_empty(), "{}", ui.screen());
    assert_eq!(status_text(&ui), Some("Deleted side"));
    assert!(!has_branch(&s, "side"));
}

#[test]
fn no_second_question_on_top_of_a_menu_opened_meanwhile() {
    let s = Scratch::new();
    two_branches(&s);
    let mut ui = Ui::open(&s);
    ui.wait_loaded(3);
    delete_branch(&mut ui, "side");
    // The menu opens before git's answer is handled.
    ui.key(KeyCode::Char('.'));
    ui.settle();
    assert_eq!(ui.app.overlays.len(), 1);
    assert!(
        matches!(ui.app.overlays.last(), Some(Overlay::Menu(_))),
        "{}",
        ui.screen()
    );
    assert_eq!(
        status_text(&ui),
        Some("side isn't fully merged, so it wasn't deleted")
    );
    assert!(has_branch(&s, "side"));
}

#[test]
fn force_push_only_pushes_the_branch_the_menu_named() {
    let remote = tempfile::tempdir().expect("tempdir");
    let s = repo_with_change();
    s.sh(&["reset", "-q", "--hard"]);
    s.sh(&["init", "-q", "--bare", &remote.path().to_string_lossy()]);
    s.sh(&["remote", "add", "origin", &remote.path().to_string_lossy()]);
    s.sh(&["branch", "other"]);
    s.sh(&["push", "-q", "-u", "origin", "main", "other"]);
    s.sh(&["commit", "-q", "--amend", "-m", "Amended on main"]);
    s.sh(&["checkout", "-q", "other"]);
    s.sh(&["commit", "-q", "--amend", "-m", "Amended on other"]);
    s.sh(&["checkout", "-q", "main"]);
    let on_remote = |b: &str| {
        s.sh(&[
            "--git-dir",
            &remote.path().to_string_lossy(),
            "rev-parse",
            b,
        ])
    };
    let (main_before, other_before) = (on_remote("main"), on_remote("other"));

    let mut ui = Ui::open(&s);
    ui.wait_loaded(4);
    ui.git('P');
    assert!(
        matches!(ui.app.overlays.last(), Some(Overlay::Menu(m)) if m.title.as_deref() == Some("Push main")),
        "no menu\n{}",
        ui.screen()
    );

    // Another branch gets checked out while the menu is open.
    s.sh(&["checkout", "-q", "other"]);
    ui.key(KeyCode::Char('f'));
    ui.settle();
    match ui.app.overlays.last() {
        Some(Overlay::Message {
            body, error: true, ..
        }) => assert!(body.as_str().contains("main isn't checked out"), "{body}"),
        _ => panic!("no error\n{}", ui.screen()),
    }
    assert_eq!(on_remote("main"), main_before);
    assert_eq!(on_remote("other"), other_before);
}

/// The color of the first cell of `text` where it appears on screen.
fn drawn_color(ui: &Ui, text: &str) -> Option<Color> {
    let buf = ui.term.backend().buffer();
    let a = buf.area;
    let n = text.len() as u16;
    (a.top()..a.bottom())
        .flat_map(|y| (a.left()..a.right().saturating_sub(n)).map(move |x| (x, y)))
        .find(|&(x, y)| (0..n).all(|i| buf[(x + i, y)].symbol() == &text[i as usize..][..1]))
        .map(|p| buf[p].fg)
}

/// Code has its colors in the first frame that shows it, whenever new
/// contents come into the detail pane. It doesn't show plain for a frame
/// or two while the highlighter catches up.
#[test]
fn code_has_its_colors_in_the_first_frame_that_shows_it() {
    let s = Scratch::new();
    s.write("main.rs", "fn first() {}\n");
    s.commit_all("one");
    s.write("main.rs", "fn second() {}\n");
    let mut ui = Ui::open(&s);
    let keyword = ui.app.theme.syntax.color(Kind::Keyword);
    assert!(keyword.is_some());

    ui.wait_undrawn("the working directory", |a| a.workdir.is_some());
    ui.draw();
    assert_eq!(drawn_color(&ui, "fn second"), keyword, "{}", ui.screen());

    // A reload, because the file changed.
    s.write("main.rs", "fn third() {}\n");
    ui.app.refresh(tergi::app::REFRESH_ALL);
    ui.wait_undrawn("the reload", |a| {
        a.workdir.as_ref().is_some_and(|w| {
            w.unstaged.iter().any(|f| {
                f.hunks
                    .iter()
                    .any(|h| h.lines.iter().any(|l| l.text.contains("third")))
            })
        })
    });
    ui.draw();
    assert_eq!(drawn_color(&ui, "fn third"), keyword, "{}", ui.screen());

    // A commit.
    ui.wait_undrawn("the history", |a| a.history.commits.len() == 1);
    ui.app.select_history(1);
    ui.wait_undrawn("the commit", |a| a.detail.commit.is_some());
    ui.draw();
    assert_eq!(drawn_color(&ui, "fn first"), keyword, "{}", ui.screen());
}

/// A file too big to lex while drawing gets its colors from the worker.
#[test]
fn a_big_file_gets_its_colors_later() {
    let s = Scratch::new();
    let comment = format!("// {}\n", "x".repeat(997));
    let lines = tergi::highlight::DRAW_LEX_BYTES / comment.len() + 1;
    s.write(
        "big.rs",
        &format!("fn big() {{}}\n{}", comment.repeat(lines)),
    );
    let mut ui = Ui::open(&s);
    let keyword = ui.app.theme.syntax.color(Kind::Keyword);
    ui.wait_undrawn("the working directory", |a| a.workdir.is_some());
    ui.draw();
    assert_eq!(drawn_color(&ui, "fn big"), Some(ui.app.theme.fg));
    ui.wait("syntax highlighting", |u| {
        drawn_color(u, "fn big") == keyword
    });
}

#[test]
fn the_theme_menu_previews_themes() {
    let s = Scratch::new();
    s.write("main.rs", "fn main() {\n    let x = \"hi\";\n}\n");
    let dir = tempfile::tempdir().expect("tempdir");
    let config = dir.path().join("config.toml");
    let mut ui = Ui::open_with_config(&s, Some(&config));
    ui.wait_loaded(0);
    // The color that `fn` in the diff is drawn in, if it's on screen.
    let drawn = |u: &Ui| {
        let buf = u.term.backend().buffer();
        let a = buf.area;
        (a.top()..a.bottom())
            .flat_map(|y| (a.left()..a.right().saturating_sub(7)).map(move |x| (x, y)))
            .find(|&(x, y)| {
                (0..7).all(|i| buf[(x + i, y)].symbol() == &"fn main"[i as usize..][..1])
            })
            .map(|p| buf[p].fg)
    };
    let keyword = |u: &Ui| u.app.theme.syntax.color(Kind::Keyword);
    ui.wait("syntax highlighting", |u| {
        drawn(u).is_some_and(|c| Some(c) == keyword(u))
    });
    let first = ui.app.theme.id;
    let first_color = keyword(&ui);
    let open = |ui: &mut Ui| {
        ui.palette("choose theme");
        assert!(
            matches!(ui.app.overlays.last(), Some(Overlay::Menu(m)) if m.title.as_deref() == Some("Theme"))
        );
    };

    // Moving through the menu switches themes, syntax colors included, and
    // Esc goes back to the theme from before. None of that is saved.
    open(&mut ui);
    ui.key(KeyCode::Down);
    let second = ui.app.theme.id;
    assert_ne!(second, first);
    assert_ne!(keyword(&ui), first_color);
    ui.wait("new syntax colors", |u| drawn(u) == keyword(u));
    ui.key(KeyCode::Esc);
    assert!(ui.app.overlays.is_empty());
    assert_eq!(ui.app.theme.id, first);
    ui.wait("the old syntax colors", |u| drawn(u) == first_color);
    assert!(!config.exists());

    // Enter keeps the theme and saves it.
    open(&mut ui);
    ui.key(KeyCode::Down);
    ui.key(KeyCode::Enter);
    assert!(ui.app.overlays.is_empty());
    assert_eq!(ui.app.theme.id, second);
    let saved = format!("theme = \"{second}\"\n");
    assert_eq!(std::fs::read_to_string(&config).expect("config"), saved);

    // Clicking outside the menu cancels it, like Esc.
    open(&mut ui);
    ui.key(KeyCode::Up);
    assert_eq!(ui.app.theme.id, first);
    ui.click(MouseButton::Left, Rect::new(0, 35, 1, 1));
    assert!(ui.app.overlays.is_empty());
    assert_eq!(ui.app.theme.id, second);
    assert_eq!(std::fs::read_to_string(&config).expect("config"), saved);
}

#[test]
fn the_terminal_theme_follows_the_terminals_colors() {
    let s = Scratch::new();
    s.write("main.rs", "fn main() {}\n");
    let dir = tempfile::tempdir().expect("tempdir");
    let config = dir.path().join("config.toml");
    std::fs::write(&config, "theme = \"terminal\"\n").expect("write config");
    let mut ui = Ui::open_with_config(&s, Some(&config));
    ui.wait_loaded(0);
    let rgb = |c: u32| Color::Rgb((c >> 16) as u8, (c >> 8) as u8, c as u8);
    let drawn_on = |u: &Ui, bg: u32| {
        let bg = rgb(bg);
        u.term
            .backend()
            .buffer()
            .content()
            .iter()
            .any(|c| c.bg == bg)
    };

    // Until the terminal reports its colors, the theme has the default's.
    assert_eq!(ui.app.theme.id, Theme::TERMINAL);
    assert_eq!(ui.app.theme.bg, Theme::default().bg);

    let ansi = [
        0x1d1f21, 0xcc6666, 0xb5bd68, 0xf0c674, 0x81a2be, 0xb294bb, 0x8abeb7, 0xc5c8c6, 0x666666,
        0xd54e53, 0xb9ca4a, 0xe7c547, 0x7aa6da, 0xc397d8, 0x70c0b1, 0xeaeaea,
    ];
    let dark = TerminalColors {
        fg: 0xc5c8c6,
        bg: 0x1d1f21,
        ansi,
    };
    let light = TerminalColors {
        fg: 0x383a42,
        bg: 0xfafafa,
        ansi,
    };
    ui.app.set_terminal_colors(Some(dark));
    assert_eq!(ui.app.theme.id, Theme::TERMINAL);
    assert_eq!(ui.app.theme.fg, rgb(dark.fg));
    ui.wait("the terminal's background", |u| drawn_on(u, dark.bg));
    ui.app.set_terminal_colors(Some(light));
    ui.wait("the new background", |u| {
        drawn_on(u, light.bg) && !drawn_on(u, dark.bg)
    });

    // Other themes don't change with the terminal, and the menu shows the
    // terminal's colors, as they are now.
    ui.palette("choose theme");
    ui.key(KeyCode::Down);
    ui.key(KeyCode::Enter);
    let chosen = ui.app.theme.id;
    assert_ne!(chosen, Theme::TERMINAL);
    ui.app.set_terminal_colors(Some(dark));
    assert_eq!(ui.app.theme.id, chosen);
    ui.palette("choose theme");
    ui.key(KeyCode::Up);
    assert_eq!(ui.app.theme.id, Theme::TERMINAL);
    assert_eq!(ui.app.theme.bg, rgb(dark.bg));

    // Without colors, it goes back to the default's.
    ui.key(KeyCode::Enter);
    ui.app.set_terminal_colors(None);
    assert_eq!(ui.app.theme.bg, Theme::default().bg);
}

#[test]
fn identifiers_can_get_colors_by_name() {
    let s = Scratch::new();
    s.write(
        "main.rs",
        "fn main() {\n    let count = 1;\n    let total = count + 1;\n}\n",
    );
    let dir = tempfile::tempdir().expect("tempdir");
    let config = dir.path().join("config.toml");
    let mut ui = Ui::open_with_config(&s, Some(&config));
    ui.wait_loaded(0);
    // The colors that each place `word` is drawn on screen starts with.
    let drawn = |u: &Ui, word: &str| -> Vec<Color> {
        let buf = u.term.backend().buffer();
        let a = buf.area;
        let n = word.len() as u16;
        (a.top()..a.bottom())
            .flat_map(|y| (a.left()..a.right().saturating_sub(n)).map(move |x| (x, y)))
            .filter(|&(x, y)| (0..n).all(|i| buf[(x + i, y)].symbol() == &word[i as usize..][..1]))
            .map(|p| buf[p].fg)
            .collect()
    };
    let colors = |u: &Ui, word: &str| {
        u.app
            .theme
            .syntax_colors(true)
            .color(Kind::Identifier, word)
            .expect("a color")
    };
    // Identifiers get colors by default.
    let rainbow = |u: &Ui| {
        let c = colors(u, "count");
        drawn(u, "count") == [c, c] && drawn(u, "total") == [colors(u, "total")]
    };
    ui.wait("identifier colors", rainbow);
    let fg = ui.app.theme.fg;
    assert_ne!(colors(&ui, "count"), fg);

    ui.palette("stop coloring identifiers");
    assert!(!ui.app.cfg.rainbow_identifiers);
    ui.wait("plain identifiers", |u| drawn(u, "count") == [fg, fg]);
    assert_eq!(
        std::fs::read_to_string(&config).expect("config"),
        "rainbow_identifiers = false\n"
    );

    ui.palette("color identifiers by name");
    assert!(ui.app.cfg.rainbow_identifiers);
    ui.wait("identifier colors again", rainbow);
}

#[test]
fn settings_follow_the_config_file() {
    let s = repo_with_change();
    let dir = tempfile::tempdir().expect("tempdir");
    let config = dir.path().join("config.toml");
    std::fs::write(&config, "tab_width = 4\n").expect("write config");
    let mut ui = Ui::open_with_config(&s, Some(&config));
    ui.wait_loaded(2);
    // Make the history wide enough to show dates.
    ui.app.history_frac = 0.7;
    let status = |u: &Ui| {
        u.app
            .status
            .as_ref()
            .map(|(m, ..)| m.clone())
            .unwrap_or_default()
    };

    std::fs::write(&config, "theme = \"nord\"\nrelative_dates = false\n").expect("write config");
    ui.wait("the new settings", |u| {
        u.app.theme.id == "nord" && !u.app.cfg.relative_dates
    });
    let c = &ui.app.history.commits[0];
    let day = tergi::util::format_day(c.time, c.offset);
    ui.wait("full dates in the history", |u| u.screen().contains(&day));

    // A change that breaks the file is ignored, and so is an unknown theme.
    for broken in [
        "theme = \"dracula\"\ntab_width = [\n",
        "theme = \"plaid\"\ntab_width = 8\n",
    ] {
        ui.app.status = None;
        std::fs::write(&config, broken).expect("write config");
        ui.wait("a warning", |u| {
            status(u).starts_with("Ignored the change to the config file")
        });
        assert_eq!(ui.app.theme.id, "nord");
        assert_eq!(ui.app.cfg.tab_width, 4);
    }

    // Fixing it applies the change.
    std::fs::write(&config, "theme = \"dracula\"\ntab_width = 8\n").expect("write config");
    ui.wait("the fixed settings", |u| {
        u.app.theme.id == "dracula" && u.app.cfg.tab_width == 8 && u.app.cfg.relative_dates
    });
}

#[test]
fn palette_commands_change_and_save_settings() {
    let s = Scratch::new();
    let lines = |name: &str, changed: usize| -> String {
        (1..=20)
            .map(|i| {
                if i == changed {
                    format!("{name} changed\n")
                } else {
                    format!("{name} {i:02}\n")
                }
            })
            .collect()
    };
    s.write("a.txt", &lines("a", 0));
    s.write("b.txt", &lines("b", 0));
    s.commit_all("Add files");
    s.write("a.txt", &lines("a", 10));
    s.commit_all("Change a");
    s.write("b.txt", &lines("b", 10));
    let dir = tempfile::tempdir().expect("tempdir");
    let config = dir.path().join("tergi").join("config.toml");
    let mut ui = Ui::open_with_config(&s, Some(&config));
    ui.wait_loaded(2);
    assert!(ui.screen().contains("b 07"), "{}", ui.screen());

    // Context lines reload the working directory's diff.
    ui.palette("context lines");
    assert!(matches!(ui.app.overlays.last(), Some(Overlay::Input(_))));
    ui.key(KeyCode::Backspace);
    ui.type_text("1");
    ui.key(KeyCode::Enter);
    // The hunk header shows the line before the hunk, so look below it.
    ui.wait("less context", |u| {
        !u.screen().contains("b 12") && u.screen().contains("b 11")
    });
    // Commits use the new number too.
    ui.select_commit(1);
    ui.wait("the commit's diff", |u| u.screen().contains("a changed"));
    assert!(
        ui.screen().contains("a 11") && !ui.screen().contains("a 12"),
        "{}",
        ui.screen()
    );

    // Numbers out of range are refused.
    ui.palette("tab width");
    ui.key(KeyCode::Backspace);
    ui.type_text("99");
    ui.key(KeyCode::Enter);
    assert_eq!(ui.app.cfg.tab_width, 4);
    ui.palette("tab width");
    ui.key(KeyCode::Backspace);
    ui.type_text("2");
    ui.key(KeyCode::Enter);
    assert_eq!(ui.app.cfg.tab_width, 2);

    // The width of commit messages goes to the message box, which `gq`
    // and the guide use.
    assert_eq!(ui.app.message.text_width, Some(72));
    ui.palette("message width");
    ui.key(KeyCode::Backspace);
    ui.key(KeyCode::Backspace);
    ui.type_text("50");
    ui.key(KeyCode::Enter);
    assert_eq!(ui.app.message.text_width, Some(50));

    ui.palette("full dates");
    assert!(!ui.app.cfg.relative_dates);

    // The folder didn't exist, so saving made it.
    let saved = std::fs::read_to_string(&config).expect("config");
    assert_eq!(
        saved,
        "context_lines = 1\ntab_width = 2\ntext_width = 50\nrelative_dates = false\n"
    );

    // Saving also started watching the file.
    std::fs::write(&config, "relative_dates = true\ntext_width = 0\n").expect("write config");
    ui.wait("relative dates again", |u| {
        u.app.cfg.relative_dates && u.app.cfg.context_lines == 3
    });
    assert_eq!(ui.app.message.text_width, None);
}

/// Three files of 80 lines each, added in the newest commit, which is
/// selected with the detail pane focused. None of them fits in the pane.
fn three_long_files() -> (Scratch, Ui) {
    let s = Scratch::new();
    s.write("other.txt", "x\n");
    s.commit_all("init");
    let lines = |name: &str| {
        (1..=80)
            .map(|i| format!("{name} line {i}\n"))
            .collect::<String>()
    };
    for name in ["a", "b", "c"] {
        s.write(&format!("{name}.txt"), &lines(name));
    }
    s.commit_all("add three files");
    let mut ui = Ui::open(&s);
    ui.wait_loaded(2);
    ui.select_commit(1);
    ui.wait("the commit's lines", |u| {
        u.app
            .detail
            .rows
            .iter()
            .filter(|r| matches!(r, Row::Line { .. }))
            .count()
            == 240
    });
    ui.key(KeyCode::Char('3'));
    (s, ui)
}

/// The text on row `n` of the detail pane's rows.
fn doc_line(ui: &Ui, n: u16) -> String {
    let a = ui.app.areas.doc;
    let buf = ui.term.backend().buffer();
    (a.x..a.right())
        .map(|x| buf[(x, a.y + n)].symbol())
        .collect()
}

/// Wheel the detail pane until row `row` is at its top.
fn scroll_doc_to(ui: &mut Ui, row: usize) {
    let a = ui.app.areas.doc;
    while ui.app.detail.scroll != row {
        let kind = if ui.app.detail.scroll < row {
            MouseEventKind::ScrollDown
        } else {
            MouseEventKind::ScrollUp
        };
        ui.mouse(kind, a.x + 1, a.y + 1);
    }
}

#[test]
fn file_headers_stay_at_the_top_while_their_files_scroll() {
    let (_s, mut ui) = three_long_files();
    let a = ui.app.areas.doc;
    let (ra, rb) = (file_row(&ui, "a.txt"), file_row(&ui, "b.txt"));
    let top = Rect::new(a.x, a.y, a.width, 1);
    let header_at = |ui: &Ui, row: usize| {
        ui.app
            .hits
            .iter()
            .filter(|(_, t)| *t == Target::DocRow(row))
            .map(|(r, _)| *r)
            .collect::<Vec<_>>()
    };

    // At its own row, the header is drawn once.
    scroll_doc_to(&mut ui, ra);
    assert_eq!(header_at(&ui, ra), [top]);
    assert!(doc_line(&ui, 0).contains("a.txt"), "{}", ui.screen());

    // Past it, the header covers the hunk header, and the lines go on
    // below it.
    scroll_doc_to(&mut ui, ra + 1);
    assert_eq!(header_at(&ui, ra), [top]);
    assert!(
        !ui.app
            .hits
            .iter()
            .any(|(_, t)| *t == Target::DocRow(ra + 1))
    );
    assert!(doc_line(&ui, 0).contains("a.txt"), "{}", ui.screen());
    assert!(doc_line(&ui, 1).contains("a line 1 "), "{}", ui.screen());
    scroll_doc_to(&mut ui, ra + 41);
    assert!(doc_line(&ui, 0).contains("a.txt"), "{}", ui.screen());
    assert!(doc_line(&ui, 1).contains("a line 41"), "{}", ui.screen());

    // It stays until the next file's header takes its place.
    scroll_doc_to(&mut ui, rb - 1);
    assert!(doc_line(&ui, 0).contains("a.txt"), "{}", ui.screen());
    assert!(doc_line(&ui, 1).contains("b.txt"), "{}", ui.screen());
    scroll_doc_to(&mut ui, rb + 2);
    assert!(header_at(&ui, ra).is_empty());
    assert_eq!(header_at(&ui, rb), [top]);
    assert!(doc_line(&ui, 0).contains("b.txt"), "{}", ui.screen());
    assert!(doc_line(&ui, 1).contains("b line 2"), "{}", ui.screen());

    // Going back up, it's the first file's again.
    scroll_doc_to(&mut ui, ra + 10);
    assert_eq!(header_at(&ui, ra), [top]);
    assert!(doc_line(&ui, 0).contains("a.txt"), "{}", ui.screen());
}

#[test]
fn clicking_the_header_at_the_top_folds_its_file_there() {
    let (_s, mut ui) = three_long_files();
    let a = ui.app.areas.doc;
    let ra = file_row(&ui, "a.txt");
    scroll_doc_to(&mut ui, ra + 20);
    ui.click(MouseButton::Left, Rect::new(a.x + 10, a.y, 1, 1));
    assert!(folded(&ui, Section::Commit, "a.txt"));
    assert_eq!(cursor_row(&ui), ui.app.detail.rows[ra]);
    // The header stays where it was, with the next file under it.
    assert_eq!(ui.app.detail.scroll, ra);
    assert!(doc_line(&ui, 0).contains("a.txt"), "{}", ui.screen());
    assert!(doc_line(&ui, 1).contains("b.txt"), "{}", ui.screen());

    // So does a fold from a line deep in the file.
    let rb = file_row(&ui, "b.txt");
    ui.app.detail_move_to(rb + 50, false);
    ui.draw();
    assert!(ui.app.detail.scroll > rb + 1);
    ui.key(KeyCode::Char(' '));
    assert!(folded(&ui, Section::Commit, "b.txt"));
    assert_eq!(ui.app.detail.cursor, rb);
    assert_eq!(ui.app.detail.scroll, rb);
    assert!(doc_line(&ui, 0).contains("b.txt"), "{}", ui.screen());
    assert!(doc_line(&ui, 1).contains("c.txt"), "{}", ui.screen());
}

#[test]
fn the_header_at_the_top_never_hides_the_cursor() {
    let (_s, mut ui) = three_long_files();
    let ra = file_row(&ui, "a.txt");
    let shown = |ui: &Ui| {
        let c = ui.app.detail.cursor;
        ui.app.hits.iter().any(|(_, t)| *t == Target::DocRow(c))
    };
    // Down the lines of the first file and back up.
    ui.app.detail_move_to(ra + 2, false);
    ui.draw();
    for key in [KeyCode::Char('j'), KeyCode::Char('k')] {
        for _ in 0..70 {
            ui.key(key);
            assert!(
                shown(&ui),
                "row {} is hidden after {key:?}\n{}",
                ui.app.detail.cursor,
                ui.screen()
            );
        }
    }
    // Back on the first line, the hunk header is under the file header.
    assert_eq!(ui.app.detail.cursor, ra + 2);
    assert_eq!(ui.app.detail.scroll, ra + 1);

    // A drag that selects lines scrolls up at the header, as it does
    // above the pane, and doesn't put the cursor under the header.
    scroll_doc_to(&mut ui, ra + 30);
    let a = ui.app.areas.doc;
    ui.mouse(MouseEventKind::Down(MouseButton::Left), a.x + 10, a.y + 5);
    assert_eq!(ui.app.detail.cursor, ra + 35);
    ui.mouse(MouseEventKind::Drag(MouseButton::Left), a.x + 10, a.y);
    assert_eq!(ui.app.detail.scroll, ra + 29);
    assert_eq!(ui.app.detail.cursor, ra + 30);
    assert!(shown(&ui), "{}", ui.screen());
    // It goes on by time while the mouse is held there, and not for each
    // cell that it crosses.
    let due = ui.app.drag_due().expect("more scrolling");
    ui.app.drag_on(due);
    ui.draw();
    assert_eq!(ui.app.detail.scroll, ra + 28);
    assert_eq!(ui.app.detail.cursor, ra + 29);
    assert!(shown(&ui), "{}", ui.screen());
    // Back over the lines, and when the button comes up, it stops.
    let y = a.y + 5;
    ui.mouse(MouseEventKind::Drag(MouseButton::Left), a.x + 10, y);
    assert_eq!(ui.app.drag_due(), None);
    let below = a.y + a.height;
    ui.mouse(MouseEventKind::Drag(MouseButton::Left), a.x + 10, below);
    assert_eq!(ui.app.detail.scroll, ra + 29);
    assert!(ui.app.drag_due().is_some());
    ui.mouse(MouseEventKind::Up(MouseButton::Left), a.x + 10, below);
    assert_eq!(ui.app.drag_due(), None);
}

/// Two files with two hunks each, changed in the newest commit, which is
/// selected with the detail pane focused.
fn two_files_two_hunks() -> (Scratch, Ui) {
    let s = Scratch::new();
    let text = |changes: &[usize]| {
        (1..=30)
            .map(|i| {
                if changes.contains(&i) {
                    format!("changed {i}\n")
                } else {
                    format!("{i}\n")
                }
            })
            .collect::<String>()
    };
    s.write("a.txt", &text(&[]));
    s.write("b.txt", &text(&[]));
    s.commit_all("init");
    s.write("a.txt", &text(&[2, 28]));
    s.write("b.txt", &text(&[2, 28]));
    s.commit_all("change both");
    let mut ui = Ui::open(&s);
    ui.wait_loaded(2);
    ui.select_commit(1);
    ui.wait("the commit's files", |u| {
        u.app
            .detail
            .rows
            .iter()
            .filter(|r| matches!(r, Row::Hunk { .. }))
            .count()
            == 4
    });
    ui.key(KeyCode::Char('3'));
    (s, ui)
}

fn cursor_row(ui: &Ui) -> Row {
    ui.app.detail.rows[ui.app.detail.cursor].clone()
}

#[test]
fn the_detail_pane_moves_by_file_then_hunk_then_line() {
    let (_s, mut ui) = two_files_two_hunks();
    assert!(matches!(cursor_row(&ui), Row::Meta(0)));

    // At the top level, j stops on the commit details that do something
    // on Enter, then on the files.
    let mut files = Vec::new();
    for _ in 0..6 {
        ui.key(KeyCode::Char('j'));
        if let Row::File { file, .. } = cursor_row(&ui) {
            files.push(file);
        }
    }
    files.dedup();
    assert_eq!(files, [0, 1]);
    ui.key(KeyCode::Char('k'));
    assert_eq!(
        cursor_row(&ui),
        Row::File {
            sec: Section::Commit,
            file: 0
        }
    );

    // l goes into the file's hunks, and j crosses into the next file.
    ui.key(KeyCode::Char('l'));
    let hunk = |file, hunk| Row::Hunk {
        sec: Section::Commit,
        file,
        hunk,
    };
    assert_eq!(cursor_row(&ui), hunk(0, 0));
    ui.key(KeyCode::Char('j'));
    assert_eq!(cursor_row(&ui), hunk(0, 1));
    ui.key(KeyCode::Char('j'));
    assert_eq!(cursor_row(&ui), hunk(1, 0));

    // Enter goes into the lines, starting at the first change.
    ui.key(KeyCode::Enter);
    let line = |ui: &Ui| match cursor_row(ui) {
        Row::Line {
            file, hunk, line, ..
        } => (file, hunk, line),
        r => panic!("the cursor is on {r:?}"),
    };
    let f = &ui.app.section_files(Section::Commit)[1];
    let (_, h, l) = line(&ui);
    assert_ne!(
        f.hunks[h].lines[l].kind,
        tergi::git::diff::LineKind::Context
    );

    // g and G stay inside the hunk.
    ui.key(KeyCode::Char('G'));
    assert_eq!(line(&ui).1, 0);
    ui.key(KeyCode::Char('g'));
    assert_eq!(line(&ui), (1, 0, 0));

    // k and j go on into the previous or next hunk, in any file.
    ui.key(KeyCode::Char('k'));
    let (file, h, l) = line(&ui);
    assert_eq!((file, h), (0, 1));
    assert_eq!(
        l + 1,
        ui.app.section_files(Section::Commit)[0].hunks[1]
            .lines
            .len()
    );
    ui.key(KeyCode::Char('j'));
    assert_eq!(line(&ui), (1, 0, 0));

    // A selection stays inside its hunk, both while Shift extends it and
    // after.
    ui.key_with(KeyCode::Down, KeyModifiers::SHIFT);
    assert!(ui.app.detail.anchor.is_some());
    for _ in 0..20 {
        ui.key(KeyCode::Char('j'));
        assert_eq!(line(&ui).1, 0);
    }
    ui.key(KeyCode::Esc);
    ui.key(KeyCode::Char('g'));
    for _ in 0..20 {
        ui.key_with(KeyCode::Up, KeyModifiers::SHIFT);
        assert_eq!(line(&ui), (1, 0, 0));
    }
    ui.key(KeyCode::Esc);
    assert_eq!(ui.app.detail.anchor, None);

    // Without one, j goes on to the last line of the diff and stops there.
    let mut hunks = Vec::new();
    for _ in 0..40 {
        ui.key(KeyCode::Char('j'));
        let (file, h, _) = line(&ui);
        hunks.push((file, h));
    }
    hunks.dedup();
    assert_eq!(hunks, [(1, 0), (1, 1)]);

    // h backs out one level at a time, and then to the history.
    ui.key(KeyCode::Char('h'));
    assert_eq!(cursor_row(&ui), hunk(1, 1));
    ui.key(KeyCode::Char('h'));
    assert_eq!(
        cursor_row(&ui),
        Row::File {
            sec: Section::Commit,
            file: 1
        }
    );
    ui.key(KeyCode::Char('h'));
    assert_eq!(ui.app.focus, tergi::app::Focus::History);
}

/// Terminals report `G` with Shift, but only Shift with a key that isn't
/// a letter selects lines.
#[test]
fn a_capital_g_moves_without_selecting_lines() {
    let (_s, mut ui) = two_files_two_hunks();
    while !matches!(cursor_row(&ui), Row::File { .. }) {
        ui.key(KeyCode::Char('j'));
    }
    ui.key(KeyCode::Char('l'));
    ui.key(KeyCode::Char('l'));
    ui.key(KeyCode::Char('g'));
    let top = ui.app.detail.cursor;
    ui.key_with(KeyCode::Char('G'), KeyModifiers::SHIFT);
    let bottom = ui.app.detail.cursor;
    assert!(bottom > top);
    assert_eq!(ui.app.detail.anchor, None);

    // Shift+End selects, and `G` keeps a selection that's already there.
    ui.key(KeyCode::Char('g'));
    ui.key_with(KeyCode::End, KeyModifiers::SHIFT);
    assert_eq!(ui.app.detail.anchor, Some(top));
    assert_eq!(ui.app.detail.cursor, bottom);
    ui.key(KeyCode::Char('g'));
    ui.key_with(KeyCode::Char('G'), KeyModifiers::SHIFT);
    assert_eq!(ui.app.detail.anchor, Some(top));
    assert_eq!(ui.app.detail.cursor, bottom);
}

/// The arrows do in the detail pane what `h` and `l` do, so the left
/// arrow leads back to the history, as the right one leads in from it.
#[test]
fn the_arrows_go_out_and_in_like_h_and_l() {
    let (_s, mut ui) = two_files_two_hunks();
    let file = Row::File {
        sec: Section::Commit,
        file: 0,
    };
    let hunk = Row::Hunk {
        sec: Section::Commit,
        file: 0,
        hunk: 0,
    };
    while cursor_row(&ui) != file {
        ui.key(KeyCode::Char('j'));
    }
    ui.key(KeyCode::Right);
    assert_eq!(cursor_row(&ui), hunk);
    ui.key(KeyCode::Right);
    assert!(matches!(
        cursor_row(&ui),
        Row::Line {
            file: 0,
            hunk: 0,
            ..
        }
    ));
    ui.key(KeyCode::Left);
    assert_eq!(cursor_row(&ui), hunk);
    ui.key(KeyCode::Left);
    assert_eq!(cursor_row(&ui), file);
    ui.key(KeyCode::Left);
    assert_eq!(ui.app.focus, Focus::History);
    ui.key(KeyCode::Right);
    assert_eq!(ui.app.focus, Focus::Detail);
    assert_eq!(cursor_row(&ui), file);
}

/// Shift with the arrows scrolls the file at the cursor sideways, as
/// Shift with the wheel does the one under the pointer.
#[test]
fn shift_and_the_arrows_scroll_sideways() {
    let s = Scratch::new();
    s.write("a.txt", "a\n");
    s.write("b.txt", "b\n");
    s.commit_all("init");
    let long = |end: &str| format!("{}{end}\n", "word ".repeat(40));
    s.write("a.txt", &long("end of a"));
    s.write("b.txt", &long("end of b"));
    s.commit_all("long lines");
    let mut ui = Ui::open(&s);
    ui.wait_loaded(2);
    ui.select_commit(1);
    ui.key(KeyCode::Char('3'));
    while !matches!(cursor_row(&ui), Row::File { file: 1, .. }) {
        ui.key(KeyCode::Char('j'));
    }
    ui.key(KeyCode::Char('l'));
    ui.key(KeyCode::Char('l'));
    let at = cursor_row(&ui);
    assert!(matches!(at, Row::Line { file: 1, .. }), "{at:?}");
    for _ in 0..40 {
        ui.key_with(KeyCode::Right, KeyModifiers::SHIFT);
    }
    let screen = ui.screen();
    assert!(screen.contains("end of b"), "{screen}");
    assert!(!screen.contains("end of a"), "{screen}");
    // The cursor stays where it was.
    assert_eq!(ui.app.focus, Focus::Detail);
    assert_eq!(cursor_row(&ui), at);
    for _ in 0..40 {
        ui.key_with(KeyCode::Left, KeyModifiers::SHIFT);
    }
    assert!(!ui.screen().contains("end of b"));
    assert_eq!(ui.app.focus, Focus::Detail);
    assert_eq!(cursor_row(&ui), at);
}

#[test]
fn moving_to_a_file_shows_the_whole_file() {
    let s = Scratch::new();
    let short = |n: usize| format!("one\ntwo {n}\nthree\n");
    let long = |n: usize| {
        (0..80)
            .map(|i| format!("line {i} {n}\n"))
            .collect::<String>()
    };
    for i in 0..8 {
        s.write(&format!("f{i}.txt"), &short(0));
    }
    s.write("long.txt", &long(0));
    s.write("z.txt", &short(0));
    s.commit_all("init");
    for i in 0..8 {
        s.write(&format!("f{i}.txt"), &short(1));
    }
    s.write("long.txt", &long(1));
    s.write("z.txt", &short(1));
    s.commit_all("change everything");
    let mut ui = Ui::open(&s);
    ui.wait_loaded(2);
    ui.select_commit(1);
    ui.wait("the commit's files", |u| {
        u.app
            .detail
            .rows
            .iter()
            .filter(|r| matches!(r, Row::File { .. }))
            .count()
            == 10
    });
    ui.key(KeyCode::Char('3'));

    // With the cursor on a file's header, the whole file is on screen, or
    // the header is at the top when the file doesn't fit. Returns whether
    // it fits.
    let check = |ui: &Ui| -> Option<bool> {
        let d = &ui.app.detail;
        let c = d.cursor;
        let Row::File { sec, file } = d.rows[c] else {
            return None;
        };
        let last = (c..d.rows.len())
            .take_while(|&i| d.rows[i].file() == Some((sec, file)))
            .last()
            .expect("the header");
        let h = usize::from(ui.app.areas.doc.height);
        let fits = last - c < h;
        if fits {
            assert!(
                d.scroll <= c && last < d.scroll + h,
                "rows {c}..={last} aren't all shown from {}\n{}",
                d.scroll,
                ui.screen()
            );
        } else {
            assert_eq!(d.scroll, c, "the header isn't at the top\n{}", ui.screen());
        }
        Some(fits)
    };

    let mut seen = Vec::new();
    for _ in 0..30 {
        ui.key(KeyCode::Char('j'));
        seen.extend(check(&ui));
    }
    for _ in 0..30 {
        ui.key(KeyCode::Char('k'));
        seen.extend(check(&ui));
    }
    for _ in 0..12 {
        ui.key(KeyCode::Char(']'));
        seen.extend(check(&ui));
    }
    for _ in 0..12 {
        ui.key(KeyCode::Char('['));
        seen.extend(check(&ui));
    }
    // Back out from the last line of the long file to its header.
    for c in ['G', 'k', 'l', 'l', 'G', 'h', 'h'] {
        ui.key(KeyCode::Char(c));
    }
    assert!(matches!(cursor_row(&ui), Row::File { .. }));
    seen.extend(check(&ui));
    assert!(seen.contains(&true) && seen.contains(&false));
}

#[test]
fn esc_backs_out_one_level_at_a_time() {
    let s = Scratch::new();
    s.write("f.txt", "1\n2\n3\n");
    s.commit_all("init");
    s.write("f.txt", "1\ntwo\nthree\n");
    let mut ui = Ui::open(&s);
    ui.wait_loaded(1);
    ui.key(KeyCode::Char('3'));
    assert_eq!(cursor_row(&ui), Row::Section(Section::Unstaged));
    ui.key(KeyCode::Char('j'));
    ui.key(KeyCode::Char('l'));
    ui.key(KeyCode::Char('l'));
    ui.key(KeyCode::Char('v'));
    ui.key(KeyCode::Char('j'));
    assert!(ui.app.detail.selection().is_some());

    // The first Esc only ends the selection.
    ui.key(KeyCode::Esc);
    assert!(ui.app.detail.selection().is_none());
    assert!(matches!(cursor_row(&ui), Row::Line { .. }));
    ui.key(KeyCode::Esc);
    assert!(matches!(cursor_row(&ui), Row::Hunk { .. }));
    ui.key(KeyCode::Esc);
    assert!(matches!(cursor_row(&ui), Row::File { .. }));
    assert!(ui.app.overlays.is_empty());
    // At the file level there is nothing left to back out of, so Esc does
    // nothing more.
    ui.key(KeyCode::Esc);
    assert!(ui.app.overlays.is_empty(), "{}", ui.screen());
    assert!(matches!(cursor_row(&ui), Row::File { .. }));
}

#[test]
fn comma_opens_the_git_menu_everywhere() {
    let s = Scratch::new();
    s.write("f.txt", "1\n2\n3\n");
    s.commit_all("one");
    s.write("f.txt", "1\n2\nthree\n");
    s.commit_all("two");
    s.write("f.txt", "1\ntwo\nthree\n");
    let mut ui = Ui::open(&s);
    ui.wait_loaded(2);
    let git_menu = |u: &Ui| matches!(u.app.overlays.last(), Some(Overlay::Menu(m)) if m.title.as_deref() == Some("Git"));
    let open_and_close = |ui: &mut Ui, what: &str| {
        ui.key(KeyCode::Char(','));
        assert!(git_menu(ui), "{what}\n{}", ui.screen());
        ui.key(KeyCode::Esc);
        assert!(ui.app.overlays.is_empty(), "{what}\n{}", ui.screen());
    };

    for pane in ['1', '2', '3'] {
        ui.key(KeyCode::Char(pane));
        open_and_close(&mut ui, &format!("pane {pane}"));
    }

    // Deep in the detail pane, with lines selected. The selection stays.
    ui.key(KeyCode::Char('j'));
    ui.key(KeyCode::Char('l'));
    ui.key(KeyCode::Char('l'));
    ui.key(KeyCode::Char('v'));
    ui.key(KeyCode::Char('j'));
    assert!(ui.app.detail.selection().is_some());
    open_and_close(&mut ui, "a line selection");
    assert!(ui.app.detail.selection().is_some());
    ui.key(KeyCode::Esc);
    ui.key(KeyCode::Esc);
    open_and_close(&mut ui, "the hunk level");
    assert!(matches!(cursor_row(&ui), Row::Hunk { .. }));

    // In the history, with commits selected. They stay selected.
    ui.key(KeyCode::Char('2'));
    ui.app.select_history(1);
    ui.key(KeyCode::Char('v'));
    ui.key(KeyCode::Char('j'));
    assert_eq!(ui.app.history.marked_rows(), [1, 2]);
    open_and_close(&mut ui, "a commit selection");
    assert_eq!(ui.app.history.marked_rows(), [1, 2]);
    ui.key(KeyCode::Esc);
    assert!(!ui.app.history.marking());

    // In the planner.
    ui.app.select_history(2);
    ui.dot('i');
    ui.wait("the planner", |u| u.app.planner.is_some());
    open_and_close(&mut ui, "the planner");
    assert!(ui.app.planner.is_some());

    // In the message box, `,` is text.
    ui.key(KeyCode::Esc);
    assert!(ui.app.planner.is_none());
    ui.git('c');
    assert_eq!(ui.app.focus, Focus::Message);
    ui.type_text("a, b");
    assert!(ui.app.overlays.is_empty(), "{}", ui.screen());
    assert_eq!(ui.app.message.text(), "a, b");
}

/// `}` and `{` scroll to the hunk they move to, like the other keys that
/// move the cursor.
#[test]
fn jumping_to_a_hunk_scrolls_to_it() {
    let (_s, mut ui) = two_files_two_hunks();
    let visible = |ui: &Ui| {
        let d = &ui.app.detail;
        (d.scroll..d.scroll + usize::from(ui.app.areas.doc.height)).contains(&d.cursor)
    };
    let last = ui
        .app
        .detail
        .rows
        .iter()
        .rposition(|r| matches!(r, Row::Hunk { .. }))
        .expect("a hunk");
    assert!(last >= usize::from(ui.app.areas.doc.height), "it all fits");
    for key in ['}', '{'] {
        for _ in 0..4 {
            ui.key(KeyCode::Char(key));
            assert!(matches!(cursor_row(&ui), Row::Hunk { .. }));
            assert!(visible(&ui), "the cursor is off screen after {key}");
        }
    }
}

#[test]
fn moving_by_hunks_opens_folded_files() {
    let (_s, mut ui) = two_files_two_hunks();
    ui.key(KeyCode::Char('Z'));
    assert_eq!(ui.app.detail.collapsed.len(), 2);
    let first = ui
        .app
        .detail
        .rows
        .iter()
        .position(|r| matches!(r, Row::File { file: 0, .. }))
        .expect("the first file");
    ui.app.detail_move_to(first, false);

    // l opens the folded file it goes into.
    ui.key(KeyCode::Char('l'));
    assert!(matches!(
        cursor_row(&ui),
        Row::Hunk {
            file: 0,
            hunk: 0,
            ..
        }
    ));
    ui.key(KeyCode::Char('j'));
    // So does j when it moves into the next file.
    ui.key(KeyCode::Char('j'));
    assert!(matches!(
        cursor_row(&ui),
        Row::Hunk {
            file: 1,
            hunk: 0,
            ..
        }
    ));
    assert!(ui.app.detail.collapsed.is_empty());

    // Space folds the file the cursor is in, from any level, and leaves
    // the cursor on its header.
    ui.key(KeyCode::Char('l'));
    ui.key(KeyCode::Char(' '));
    assert_eq!(
        cursor_row(&ui),
        Row::File {
            sec: Section::Commit,
            file: 1
        }
    );
    assert_eq!(ui.app.detail.collapsed.len(), 1);

    // Going back over the folded first file opens it too, at its last hunk.
    ui.app.detail.collapsed.clear();
    ui.key(KeyCode::Char('Z'));
    ui.app.detail.collapsed.retain(|(_, p)| p == "a.txt");
    ui.app.rebuild_doc();
    let hunk = ui
        .app
        .detail
        .rows
        .iter()
        .position(|r| {
            matches!(
                r,
                Row::Hunk {
                    file: 1,
                    hunk: 0,
                    ..
                }
            )
        })
        .expect("a hunk of the second file");
    ui.app.detail_move_to(hunk, false);
    ui.key(KeyCode::Char('k'));
    assert!(matches!(
        cursor_row(&ui),
        Row::Hunk {
            file: 0,
            hunk: 1,
            ..
        }
    ));
}

#[test]
fn moving_by_lines_opens_folded_files() {
    let (_s, mut ui) = two_files_two_hunks();
    let line_of = |ui: &Ui, f: usize, h: usize, last: bool| {
        let rows = &ui.app.detail.rows;
        let mut at = (0..rows.len()).filter(|&i| {
            matches!(
                rows[i],
                Row::Line { file, hunk, .. } if file == f && hunk == h
            )
        });
        if last { at.next_back() } else { at.next() }.expect("the hunk's lines")
    };

    // j from the last line of the first file opens the folded second one.
    ui.app
        .detail
        .collapsed
        .insert((Section::Commit, "b.txt".into()));
    ui.app.rebuild_doc();
    let i = line_of(&ui, 0, 1, true);
    ui.app.detail_move_to(i, false);
    ui.key(KeyCode::Char('j'));
    assert!(ui.app.detail.collapsed.is_empty());
    assert_eq!(ui.app.detail.cursor, line_of(&ui, 1, 0, false));

    // k from the first line of the second file opens the folded first one,
    // at its last line.
    ui.app
        .detail
        .collapsed
        .insert((Section::Commit, "a.txt".into()));
    ui.app.rebuild_doc();
    ui.key(KeyCode::Char('k'));
    assert!(ui.app.detail.collapsed.is_empty());
    assert_eq!(ui.app.detail.cursor, line_of(&ui, 0, 1, true));
}

#[test]
fn actions_on_the_selection_need_a_dot_first() {
    let s = repo_with_change();
    let mut ui = Ui::open(&s);
    ui.wait_loaded(2);
    ui.select_commit(1);
    ui.key(KeyCode::Char('2'));

    // On its own, d doesn't drop the commit.
    ui.key(KeyCode::Char('d'));
    assert!(ui.app.overlays.is_empty(), "{}", ui.screen());
    ui.dot('d');
    assert!(
        matches!(ui.app.overlays.last(), Some(Overlay::Confirm { .. })),
        "{}",
        ui.screen()
    );
    ui.key(KeyCode::Esc);

    // Ctrl+J is an item in the menu, so it doesn't move the menu's selection.
    ui.key(KeyCode::Char('.'));
    ui.key_with(KeyCode::Char('j'), KeyModifiers::CONTROL);
    assert!(ui.app.overlays.is_empty(), "{}", ui.screen());
    ui.wait("the commit to move", |u| u.app.busy.is_none());
}

#[test]
fn the_focused_pane_has_a_lit_border() {
    let s = repo_with_change();
    let mut ui = Ui::open(&s);
    ui.wait_loaded(2);
    // The color of the top left corner of each pane's border.
    let corners = |u: &Ui| {
        let buf = u.term.backend().buffer();
        let a = &u.app.areas;
        [a.sidebar_frame, a.history_frame, a.detail_frame].map(|r| {
            assert_eq!(buf[(r.x, r.y)].symbol(), "╭", "{}", u.screen());
            buf[(r.x, r.y)].fg
        })
    };
    let (lit, unlit) = (ui.app.theme.accent, ui.app.theme.border);
    for (focus, expected) in [
        (Focus::Sidebar, [lit, unlit, unlit]),
        (Focus::History, [unlit, lit, unlit]),
        (Focus::Detail, [unlit, unlit, lit]),
        (Focus::Message, [unlit, unlit, lit]),
    ] {
        ui.app.focus = focus;
        ui.draw();
        assert_eq!(corners(&ui), expected, "{focus:?}");
    }

    // The message editor takes the keys, so its pane is the lit one.
    ui.app.focus = Focus::History;
    ui.select_commit(1);
    ui.dot('r');
    ui.wait("the message editor", |u| u.app.edit.is_some());
    assert_eq!(corners(&ui), [unlit, unlit, lit]);
}

/// `z` makes the focused pane fill the window, and the zoom follows the
/// focus until `z` ends it.
#[test]
fn zooming_a_pane_hides_the_others() {
    let s = repo_with_change();
    let mut ui = Ui::open(&s);
    ui.wait_loaded(2);
    ui.select_commit(1);
    let frames = |u: &Ui| {
        let a = &u.app.areas;
        [a.sidebar_frame, a.history_frame, a.detail_frame]
    };
    let before = frames(&ui);
    let body = ui.app.areas.body;
    let none = Rect::default();
    let shows = |u: &Ui, what: &str| u.screen().contains(what);
    assert!(!shows(&ui, "Unzoom pane"));

    ui.key(KeyCode::Char('z'));
    assert_eq!(frames(&ui), [none, body, none]);
    assert!(shows(&ui, "Add notes"), "{}", ui.screen());
    assert!(!shows(&ui, "BRANCHES"), "{}", ui.screen());
    assert!(!shows(&ui, "notes.txt"), "{}", ui.screen());
    assert!(shows(&ui, "Unzoom pane"), "{}", ui.screen());
    assert!(
        !ui.app
            .hits
            .iter()
            .any(|(_, t)| matches!(t, Target::Splitter(_) | Target::DocRow(_))),
    );

    ui.key(KeyCode::Char('l'));
    assert_eq!(frames(&ui), [none, none, body]);
    assert!(shows(&ui, "notes.txt"), "{}", ui.screen());
    ui.key(KeyCode::Char('1'));
    assert_eq!(frames(&ui), [body, none, none]);
    assert!(shows(&ui, "BRANCHES"), "{}", ui.screen());

    // The message editor is in the detail pane, whatever has the focus.
    ui.key(KeyCode::Char('2'));
    ui.dot('r');
    ui.wait("the message editor", |u| u.app.edit.is_some());
    assert_eq!(frames(&ui), [none, none, body]);
    // It takes `z` as text.
    ui.key(KeyCode::Char('z'));
    assert!(ui.app.zoomed);
    ui.key(KeyCode::Esc);
    assert_eq!(frames(&ui), [none, body, none]);

    ui.key(KeyCode::Char('z'));
    assert_eq!(frames(&ui), before);

    // Asking for the sidebar shows it next to the other panes.
    ui.key(KeyCode::Char('z'));
    ui.key_with(KeyCode::Char('b'), KeyModifiers::CONTROL);
    assert_eq!(frames(&ui), before);
}

fn resize(ui: &mut Ui, w: u16, h: u16) {
    ui.term = Terminal::new(TestBackend::new(w, h)).expect("terminal");
    ui.handle(AppEvent::Input(Event::Resize(w, h)));
}

/// The keys go on to the history, as when Ctrl+B hides the sidebar.
#[test]
fn a_sidebar_that_a_narrow_window_hides_loses_the_focus() {
    let s = repo_with_change();
    let mut ui = Ui::open(&s);
    ui.wait_loaded(2);
    ui.key(KeyCode::Char('1'));
    assert_eq!(ui.app.focus, Focus::Sidebar);
    let side = ui.app.sidebar.selected;
    resize(&mut ui, 90, 36);
    // The next key can come before the next frame.
    ui.key(KeyCode::Char('j'));
    assert_eq!(ui.app.areas.sidebar_frame, Rect::default());
    assert_eq!(ui.app.focus, Focus::History);
    assert_eq!(ui.app.sidebar.selected, side);
    assert_eq!(ui.app.history.selected_row(), Some(1));

    // Asked for, the sidebar shows in a window this narrow too, but not in
    // one where the other panes would have no room.
    ui.key(KeyCode::Char('1'));
    assert!(ui.app.areas.sidebar_frame.width > 0, "{}", ui.screen());
    assert_eq!(ui.app.focus, Focus::Sidebar);
    resize(&mut ui, 39, 36);
    ui.draw();
    assert_eq!(ui.app.areas.sidebar_frame, Rect::default());
    assert_eq!(ui.app.focus, Focus::History);
    ui.key(KeyCode::Char('h'));
    assert_eq!(ui.app.focus, Focus::History);
    ui.key(KeyCode::Char('1'));
    assert_eq!(ui.app.focus, Focus::History);
}

/// While the sidebar is zoomed, it's on the screen in a window of any
/// width.
#[test]
fn a_zoomed_sidebar_keeps_the_focus_in_a_narrow_window() {
    let s = repo_with_change();
    let mut ui = Ui::open(&s);
    ui.wait_loaded(2);
    ui.key(KeyCode::Char('1'));
    ui.key(KeyCode::Char('z'));
    resize(&mut ui, 90, 36);
    ui.draw();
    assert_eq!(ui.app.focus, Focus::Sidebar);
    assert_eq!(ui.app.areas.sidebar_frame, ui.app.areas.body);
    ui.key(KeyCode::Char('z'));
    assert_eq!(ui.app.areas.sidebar_frame, Rect::default());
    assert_eq!(ui.app.focus, Focus::History);
}

/// The message editor gives the focus back to the pane that had it,
/// unless that is hidden by then.
#[test]
fn closing_the_message_editor_gives_no_focus_to_a_hidden_sidebar() {
    let s = repo_with_change();
    let mut ui = Ui::open(&s);
    ui.wait_loaded(2);
    ui.select_commit(1);
    // The editor opens once git has answered with the message.
    ui.dot('r');
    ui.key(KeyCode::Char('1'));
    ui.wait("the message editor", |u| u.app.edit.is_some());
    assert_eq!(ui.app.focus, Focus::Sidebar);
    resize(&mut ui, 90, 36);
    ui.key(KeyCode::Esc);
    assert!(ui.app.edit.is_none());
    assert_eq!(ui.app.focus, Focus::History);
}

/// The planner takes the sidebar's place too while it is zoomed.
#[test]
fn zooming_the_planner_hides_the_sidebar() {
    let s = repo_with_change();
    let mut ui = Ui::open(&s);
    ui.wait_loaded(2);
    ui.select_commit(2);
    ui.dot('i');
    ui.wait("the planner", |u| u.app.planner.is_some());
    let before = ui.app.areas.planner_frame;
    let body = ui.app.areas.body;
    assert!(before.width < body.width);
    ui.key(KeyCode::Char('z'));
    assert_eq!(ui.app.areas.planner_frame, body);
    assert!(!ui.screen().contains("BRANCHES"), "{}", ui.screen());
    ui.key(KeyCode::Char('z'));
    assert_eq!(ui.app.areas.planner_frame, before);
}

/// A long message takes fewer rows in a wider pane. The cursor's row
/// stays where it is on the screen all the same.
#[test]
fn zooming_keeps_the_cursor_in_place() {
    let s = Scratch::new();
    s.write("a.txt", "a\n");
    let body = "Some words that wrap in a narrow pane. ".repeat(20);
    s.commit_all(&format!("Add a\n\n{body}"));
    let lines: String = (0..100).map(|i| format!("line {i}\n")).collect();
    s.write("a.txt", &lines);
    s.sh(&["add", "a.txt"]);
    s.sh(&["commit", "-q", "--amend", "--no-edit"]);
    let mut ui = Ui::open(&s);
    ui.wait_loaded(1);
    ui.select_commit(1);
    ui.draw();
    ui.key(KeyCode::Char('l'));
    for _ in 0..2 {
        ui.key(KeyCode::Char('G'));
        ui.key(KeyCode::Char('l'));
    }
    for _ in 0..50 {
        ui.key(KeyCode::Char('j'));
    }
    let place = |u: &Ui| {
        let d = &u.app.detail;
        (d.cursor - d.scroll, d.rows.len())
    };
    let (at, rows) = place(&ui);
    assert!(ui.app.detail.scroll > 0);
    ui.key(KeyCode::Char('z'));
    let (zoomed_at, zoomed_rows) = place(&ui);
    assert!(zoomed_rows < rows, "the message didn't wrap differently");
    assert_eq!(zoomed_at, at);
    ui.key(KeyCode::Char('z'));
    assert_eq!(place(&ui), (at, rows));
}

/// Space picks changes in a split, so `f` folds files there, and `z`
/// zooms as it does everywhere else.
#[test]
fn zooming_and_folding_in_a_split() {
    let s = repo_to_split("Change things");
    let mut ui = start_split(&s);
    ui.key(KeyCode::Char('z'));
    assert!(ui.app.split.is_some());
    assert_eq!(ui.app.areas.detail_frame, ui.app.areas.body);
    ui.app.detail_move_to(file_row(&ui, "b.txt"), false);
    let rows = ui.app.detail.rows.len();
    ui.key(KeyCode::Char('f'));
    assert!(ui.app.detail.rows.len() < rows, "{}", ui.screen());
    ui.key(KeyCode::Char('f'));
    assert_eq!(ui.app.detail.rows.len(), rows);
}

#[test]
fn dragging_a_border_resizes_the_panes() {
    let s = repo_with_change();
    let mut ui = Ui::open(&s);
    ui.wait_loaded(2);
    let handle = ui.find_hit(|t| *t == Target::Splitter(tergi::app::Splitter::Sidebar));
    assert_eq!(handle.width, 2);
    assert_eq!(handle.x, ui.app.areas.sidebar_frame.right() - 1);
    let start = handle.x;
    ui.mouse(MouseEventKind::Down(MouseButton::Left), start, 5);
    ui.mouse(MouseEventKind::Drag(MouseButton::Left), start + 6, 5);
    ui.mouse(MouseEventKind::Up(MouseButton::Left), start + 6, 5);
    // The sidebar's right border follows the pointer.
    assert_eq!(ui.app.areas.sidebar_frame.right() - 1, start + 6);
    assert_eq!(ui.app.areas.history_frame.x, start + 7);

    let handle = ui.find_hit(|t| *t == Target::Splitter(tergi::app::Splitter::History));
    let start = handle.x;
    ui.mouse(MouseEventKind::Down(MouseButton::Left), start + 1, 5);
    ui.mouse(MouseEventKind::Drag(MouseButton::Left), start - 10, 5);
    ui.mouse(MouseEventKind::Up(MouseButton::Left), start - 10, 5);
    let moved = ui.app.areas.history_frame.right() as i32 - (start as i32 - 10);
    assert!(moved.abs() <= 1, "{}", ui.screen());
}

/// Select the tag `name` in the sidebar and press `.P` on it.
fn push_tag(ui: &mut Ui, name: &str) {
    ui.app.sidebar_visible = Some(true);
    ui.run_cmd(Cmd::Focus(Focus::Sidebar));
    ui.draw();
    let i = ui
        .app
        .sidebar
        .rows
        .iter()
        .position(|r| matches!(r, SideRow::Tag(i) if ui.app.refs.tags[*i].name == name))
        .expect("a row for the tag");
    ui.app.sidebar_select(i);
    ui.dot('P');
    ui.settle();
}

#[test]
fn pushes_a_tag_where_git_push_would() {
    let s = Scratch::new();
    s.write("a.txt", "a\n");
    s.commit_all("Add a");
    let remotes = tempfile::tempdir().expect("tempdir");
    // "lima" comes before "origin" in `git remote`.
    let mut paths = Vec::new();
    for name in ["lima", "origin"] {
        let p = remotes.path().join(name);
        let p = p.to_str().expect("UTF-8 temporary path").to_string();
        s.sh(&["init", "-q", "--bare", &p]);
        s.sh(&["remote", "add", name, &p]);
        paths.push(p);
    }
    let tags = |i: usize| s.sh(&["--git-dir", &paths[i], "tag"]);
    s.sh(&["tag", "v1"]);
    s.sh(&["tag", "v2"]);
    let mut ui = Ui::open(&s);
    ui.wait_loaded(1);
    ui.run_cmd(Cmd::ToggleSideSection(SideKey::Header("tags".into())));

    push_tag(&mut ui, "v1");
    assert!(
        ui.screen().contains("Pushed v1 to origin"),
        "{}",
        ui.screen()
    );
    assert_eq!((tags(0).as_str(), tags(1).as_str()), ("", "v1\n"));

    s.sh(&["config", "remote.pushDefault", "lima"]);
    push_tag(&mut ui, "v2");
    assert_eq!((tags(0).as_str(), tags(1).as_str()), ("v2\n", "v1\n"));
}

/// Bare repositories added to `s` as remotes with these names, and their
/// paths. They live in `dir`.
fn bare_remotes(s: &Scratch, dir: &tempfile::TempDir, names: &[&str]) -> Vec<String> {
    names
        .iter()
        .map(|name| {
            let p = dir.path().join(name);
            let p = p.to_str().expect("UTF-8 temporary path").to_string();
            s.sh(&["init", "-q", "--bare", &p]);
            s.sh(&["remote", "add", name, &p]);
            p
        })
        .collect()
}

/// The branches of the bare repository at `path`, one per line.
fn heads_of(s: &Scratch, path: &str) -> String {
    s.sh(&["--git-dir", path, "branch", "--format=%(refname:short)"])
}

/// The labels of the open menu's items, and the one that is selected.
fn wait_for_menu(ui: &mut Ui, title: &str) -> (Vec<String>, usize) {
    ui.wait("the menu", |u| {
        matches!(u.app.overlays.last(), Some(Overlay::Menu(m)) if m.title.as_deref() == Some(title))
    });
    match ui.app.overlays.last() {
        Some(Overlay::Menu(m)) => (
            m.items.iter().map(|a| a.label.clone()).collect(),
            m.selected,
        ),
        _ => unreachable!(),
    }
}

#[test]
fn pushing_a_branch_without_an_upstream_asks_which_remote() {
    let s = Scratch::new();
    s.write("a.txt", "a\n");
    s.commit_all("Add a");
    let dir = tempfile::tempdir().expect("tempdir");
    // "lima" comes before "origin" in `git remote`.
    let paths = bare_remotes(&s, &dir, &["lima", "origin"]);
    let heads = |i: usize| heads_of(&s, &paths[i]);
    s.sh(&["branch", "other"]);
    let mut ui = Ui::open(&s);
    ui.wait_loaded(1);

    // The menu starts on the remote that `git push` would choose.
    ui.git('P');
    ui.key(KeyCode::Char('P'));
    let menu = wait_for_menu(&mut ui, "main has no upstream. Push to:");
    assert_eq!(menu, (vec!["lima".into(), "origin".into()], 1));
    ui.key(KeyCode::Enter);
    ui.settle();
    assert_eq!((heads(0).as_str(), heads(1).as_str()), ("", "main\n"));
    assert_eq!(
        s.sh(&["rev-parse", "--abbrev-ref", "main@{u}"]),
        "origin/main\n"
    );

    s.sh(&["config", "remote.pushDefault", "lima"]);
    s.sh(&["checkout", "-q", "other"]);
    ui.wait("other to be checked out", |u| {
        u.app
            .refs
            .current_branch()
            .is_some_and(|b| b.name == "other")
    });
    ui.git('P');
    ui.key(KeyCode::Char('P'));
    let menu = wait_for_menu(&mut ui, "other has no upstream. Push to:");
    assert_eq!(menu.1, 0);
    // But the user can choose another.
    ui.key(KeyCode::Down);
    ui.key(KeyCode::Enter);
    ui.settle();
    assert_eq!(
        (heads(0).as_str(), heads(1).as_str()),
        ("", "main\nother\n")
    );
    assert_eq!(
        s.sh(&["rev-parse", "--abbrev-ref", "other@{u}"]),
        "origin/other\n"
    );
}

/// Open the dialog that pushes main to a remote, and wait for it.
fn open_push_dialog(ui: &mut Ui) {
    ui.git('P');
    ui.key(KeyCode::Char('t'));
    ui.wait("the push dialog", |u| {
        matches!(u.app.overlays.last(), Some(Overlay::Push(_)))
    });
}

/// The push dialog's chosen row, whether its boxes are checked, and the
/// row with the cursor.
fn push_dialog(ui: &Ui) -> (usize, bool, bool, usize) {
    match ui.app.overlays.last() {
        Some(Overlay::Push(d)) => (d.target, d.set_upstream, d.force, d.selected),
        _ => panic!("the push dialog isn't open\n{}", ui.screen()),
    }
}

#[test]
fn the_push_dialog_pushes_to_one_remote_or_all_of_them() {
    let s = Scratch::new();
    s.write("a.txt", "a\n");
    s.commit_all("Add a");
    let dir = tempfile::tempdir().expect("tempdir");
    let paths = bare_remotes(&s, &dir, &["lima", "origin"]);
    s.sh(&["push", "-q", "-u", "origin", "main"]);
    let tip = |i: usize| s.sh(&["--git-dir", &paths[i], "rev-parse", "main"]);
    let up = || s.sh(&["rev-parse", "--abbrev-ref", "main@{u}"]);
    let mut ui = Ui::open(&s);
    ui.wait_loaded(1);

    // It starts on the upstream's remote, and with the boxes unchecked.
    // The rows are lima, origin, all remotes, upstream and force.
    open_push_dialog(&mut ui);
    assert!(ui.screen().contains("Push main to:"), "{}", ui.screen());
    assert_eq!(push_dialog(&ui), (1, false, false, 1));
    // Enter on a remote pushes there.
    ui.key(KeyCode::Up);
    ui.key(KeyCode::Enter);
    ui.settle();
    assert_eq!(heads_of(&s, &paths[0]), "main\n");
    assert_eq!(up(), "origin/main\n");

    // A branch can't have every remote as its upstream, so that box does
    // nothing when pushing to all of them.
    s.write("b.txt", "b\n");
    let head = s.commit_all("Add b");
    ui.wait_loaded(2);
    open_push_dialog(&mut ui);
    ui.key(KeyCode::Down);
    ui.key(KeyCode::Char(' '));
    ui.key(KeyCode::Down);
    ui.key(KeyCode::Char(' '));
    assert_eq!(push_dialog(&ui), (2, false, false, 3));
    ui.key(KeyCode::Char('P'));
    ui.settle();
    assert_eq!(
        (tip(0).trim(), tip(1).trim()),
        (head.as_str(), head.as_str())
    );
    assert_eq!(up(), "origin/main\n");

    // The boxes start over each time. Make lima the upstream, by mouse.
    open_push_dialog(&mut ui);
    assert_eq!(push_dialog(&ui), (1, false, false, 1));
    for row in [0, 3] {
        let r = ui.find_hit(|t| *t == Target::Checkbox(row));
        ui.click(MouseButton::Left, r);
    }
    assert_eq!(push_dialog(&ui), (0, true, false, 3));
    let r = ui.find_hit(|t| *t == Target::Button(Cmd::SubmitInput));
    ui.click(MouseButton::Left, r);
    ui.settle();
    assert_eq!(up(), "lima/main\n");

    // Without an upstream, the box starts out checked.
    s.sh(&["branch", "--unset-upstream"]);
    ui.wait("the upstream to go", |u| {
        u.app
            .refs
            .current_branch()
            .is_some_and(|b| b.upstream.is_none())
    });
    open_push_dialog(&mut ui);
    assert!(push_dialog(&ui).1);
}

#[test]
fn setting_an_upstream_that_does_not_exist_offers_to_create_it() {
    let s = Scratch::new();
    s.write("a.txt", "a\n");
    s.commit_all("Add a");
    let dir = tempfile::tempdir().expect("tempdir");
    let paths = bare_remotes(&s, &dir, &["origin"]);
    s.sh(&["push", "-q", "origin", "main:existing"]);
    s.sh(&["fetch", "-q", "origin"]);
    let up = || {
        s.sh(&[
            "for-each-ref",
            "--format=%(upstream:short)",
            "refs/heads/main",
        ])
    };
    let mut ui = Ui::open(&s);
    ui.wait_loaded(1);
    let set_upstream = |ui: &mut Ui, name: &str| {
        ui.run_cmd(Cmd::SetUpstream("main".into()));
        match ui.app.overlays.last_mut() {
            Some(Overlay::Input(b)) => b.text.set_text(name),
            _ => panic!("no input\n{}", ui.screen()),
        }
        ui.key(KeyCode::Enter);
    };

    // A branch that exists is tracked right away.
    set_upstream(&mut ui, "origin/existing");
    ui.settle();
    assert_eq!(up(), "origin/existing\n");

    // One that doesn't gets created first, if the user wants.
    set_upstream(&mut ui, "origin/topic");
    match ui.app.overlays.last() {
        Some(Overlay::Confirm { title, body, .. }) => {
            assert_eq!(title, "Create remote branch?");
            assert!(
                body.as_str().contains("origin has no branch topic"),
                "{body}"
            );
        }
        _ => panic!("no question\n{}", ui.screen()),
    }
    ui.key(KeyCode::Char('n'));
    assert!(ui.app.overlays.is_empty());
    assert_eq!(up(), "origin/existing\n");
    set_upstream(&mut ui, "origin/topic");
    ui.key(KeyCode::Enter);
    ui.settle();
    assert_eq!(heads_of(&s, &paths[0]), "existing\ntopic\n");
    assert_eq!(up(), "origin/topic\n");
}

#[test]
fn reverts_a_hunk_and_lines_of_a_commit() {
    let s = Scratch::new();
    let base: String = (1..=30).map(|i| format!("{i}\n")).collect();
    s.write("f.txt", &base);
    s.commit_all("init");
    let changed = base
        .replace("\n2\n", "\ntwo\n")
        .replace("\n25\n", "\n25\nnew\n");
    s.write("f.txt", &changed);
    s.commit_all("change");
    let mut ui = Ui::open(&s);
    ui.wait_loaded(2);
    ui.select_commit(1);
    ui.key(KeyCode::Char('3'));

    // The second hunk, from its header.
    let at = ui
        .app
        .detail
        .rows
        .iter()
        .position(|r| {
            matches!(
                r,
                Row::Hunk {
                    sec: Section::Commit,
                    hunk: 1,
                    ..
                }
            )
        })
        .expect("the second hunk");
    ui.app.detail_move_to(at, false);
    ui.key(KeyCode::Char('.'));
    assert!(ui.screen().contains("Revert hunk"), "{}", ui.screen());
    ui.key(KeyCode::Char('V'));
    ui.settle();
    assert!(ui.app.overlays.is_empty(), "{}", ui.screen());
    assert_eq!(s.read("f.txt"), changed.replace("\nnew\n", "\n"));
    // Only the working tree changes.
    assert_eq!(s.index("f.txt"), changed);

    // The lines of the first hunk, selected with v.
    let files = ui.app.section_files(Section::Commit).to_vec();
    let has = |hunk: usize, l: Option<usize>, text: &str| {
        l.is_some_and(|l| files[0].hunks[hunk].lines[l].text == text)
    };
    let at = ui
        .app
        .detail
        .rows
        .iter()
        .position(|r| match *r {
            Row::Line { hunk, line, .. } => has(hunk, Some(line), "2"),
            Row::Split {
                hunk, left, right, ..
            } => has(hunk, left, "2") || has(hunk, right, "2"),
            _ => false,
        })
        .expect("the removed line");
    ui.app.detail_move_to(at, false);
    ui.key(KeyCode::Char('v'));
    if !matches!(ui.app.detail.rows[at], Row::Split { .. }) {
        ui.key(KeyCode::Char('j'));
    }
    ui.key(KeyCode::Char('.'));
    assert!(ui.screen().contains("Revert lines"), "{}", ui.screen());
    ui.key(KeyCode::Char('V'));
    ui.settle();
    assert!(ui.app.overlays.is_empty(), "{}", ui.screen());
    assert_eq!(s.read("f.txt"), base);
}

/// Select the branch `name` in the sidebar, or the remote branch or tag.
fn select_ref(ui: &mut Ui, name: &str, kind: fn(&SideRow) -> bool) {
    ui.app.sidebar_visible = Some(true);
    ui.run_cmd(Cmd::Focus(Focus::Sidebar));
    let refs = &ui.app.refs;
    let row = ui
        .app
        .sidebar
        .rows
        .iter()
        .position(|r| {
            kind(r)
                && match r {
                    SideRow::Branch(i) => refs.branches[*i].name == name,
                    SideRow::RemoteBranch(i) => refs.remote_branches[*i].full_name() == name,
                    SideRow::Tag(i) => refs.tags[*i].name == name,
                    _ => false,
                }
        })
        .unwrap_or_else(|| panic!("no row for {name}\n{}", ui.screen()));
    ui.app.sidebar_select(row);
}

#[test]
fn the_sidebar_acts_on_the_chosen_ref_among_those_with_the_same_name() {
    let s = Scratch::new();
    s.write("a.txt", "a\n");
    let base = s.commit_all("base");
    let commit_on = |name: &str| {
        s.sh(&["checkout", "-q", "--detach", &base]);
        s.write(&format!("{name}.txt"), "x\n");
        s.commit_all(name)
    };
    // The tag `v1` and the local branch `origin/topic` are on the first
    // commit. The branch `v1` and the remote branch aren't.
    let v1 = commit_on("one");
    let topic = commit_on("two");
    s.sh(&["update-ref", "refs/heads/v1", &v1]);
    s.sh(&["update-ref", "refs/remotes/origin/topic", &topic]);
    s.sh(&["update-ref", "refs/tags/v1", &base]);
    s.sh(&["update-ref", "refs/heads/origin/topic", &base]);
    s.sh(&["checkout", "-q", "main"]);
    s.write("b.txt", "b\n");
    let main = s.commit_all("On main");
    let mut ui = Ui::open(&s);
    ui.wait_loaded(4);
    let branch = |r: &SideRow| matches!(r, SideRow::Branch(_));
    let remote = |r: &SideRow| matches!(r, SideRow::RemoteBranch(_));
    let tag = |r: &SideRow| matches!(r, SideRow::Tag(_));
    // The tags start out folded.
    ui.run_cmd(Cmd::ToggleSideSection(SideKey::Header("tags".into())));

    // Merge, from the menu.
    for (name, kind, id, subject) in [
        (
            "v1",
            branch as fn(&SideRow) -> bool,
            &v1,
            "Merge branch 'v1'",
        ),
        (
            "origin/topic",
            remote,
            &topic,
            "Merge remote-tracking branch 'origin/topic'",
        ),
    ] {
        select_ref(&mut ui, name, kind);
        ui.dot('M');
        ui.settle();
        assert_eq!(status_text(&ui), Some(format!("Merged {name}").as_str()));
        assert_eq!(s.sh(&["rev-parse", "HEAD^2"]).trim(), id);
        assert_eq!(s.sh(&["log", "-1", "--format=%s"]).trim(), subject);
    }

    // Rebase.
    s.sh(&["reset", "-q", "--hard", &main]);
    select_ref(&mut ui, "v1", branch);
    ui.dot('R');
    ui.settle();
    assert_eq!(s.sh(&["rev-parse", "HEAD~"]).trim(), v1);

    // New branch. The input box names the ref as the sidebar does.
    for (i, (name, kind, id)) in [
        ("v1", branch as fn(&SideRow) -> bool, &v1),
        ("v1", tag, &base),
        ("origin/topic", remote, &topic),
        ("origin/topic", branch, &base),
    ]
    .into_iter()
    .enumerate()
    {
        select_ref(&mut ui, name, kind);
        ui.dot('b');
        let hint = format!("Created at {name} and checked out");
        assert!(ui.screen().contains(&hint), "{}", ui.screen());
        ui.type_text(&format!("new{i}"));
        ui.key(KeyCode::Enter);
        ui.settle();
        let head = s.sh(&["rev-parse", "HEAD"]);
        assert_eq!(head.trim(), id, "{name}: {}", ui.screen());
    }

    // Check out.
    select_ref(&mut ui, "v1", branch);
    ui.dot(' ');
    ui.settle();
    assert_eq!(s.sh(&["symbolic-ref", "HEAD"]), "refs/heads/v1\n");
}

/// Git's short name for a checked out branch `v1` is `heads/v1` when there
/// is a tag `v1` too. Push compares it with the branch the menu named.
#[test]
fn pushing_a_branch_with_the_name_of_a_tag() {
    let s = Scratch::new();
    s.write("a.txt", "a\n");
    s.commit_all("Add a");
    let dir = tempfile::tempdir().expect("tempdir");
    let origin = &bare_remotes(&s, &dir, &["origin"])[0];
    s.sh(&["checkout", "-q", "-b", "v1"]);
    s.sh(&["push", "-q", "-u", "origin", "v1"]);
    s.sh(&["tag", "v1"]);
    s.write("a.txt", "b\n");
    let tip = s.commit_all("Change a");
    let mut ui = Ui::open(&s);
    ui.wait_loaded(2);
    ui.git('P');
    ui.key(KeyCode::Char('P'));
    ui.settle();
    assert_eq!(status_text(&ui), Some("Pushed"), "{}", ui.screen());
    let pushed = s.sh(&["--git-dir", origin, "rev-parse", "refs/heads/v1"]);
    assert_eq!(pushed.trim(), tip);
    // Delete on remote, when the remote has the tag as well.
    s.sh(&["push", "-q", "origin", "refs/tags/v1"]);
    ui.wait("the remote branch", |u| {
        !u.app.refs.remote_branches.is_empty()
    });
    select_ref(&mut ui, "origin/v1", |r| {
        matches!(r, SideRow::RemoteBranch(_))
    });
    ui.dot('d');
    ui.key(KeyCode::Char('y'));
    ui.settle();
    assert_eq!(status_text(&ui), Some("Deleted v1 on origin"));
    let left = s.sh(&["--git-dir", origin, "for-each-ref", "--format=%(refname)"]);
    assert_eq!(left, "refs/tags/v1\n");
}

/// Git's errors can have several lines, and the status bar has one.
#[test]
fn errors_in_the_status_bar_are_on_one_line() {
    let s = repo_with_change();
    let mut ui = Ui::open(&s);
    ui.app.set_status(
        "It failed:\nerror: a\r\nfatal: b\n",
        tergi::app::Level::Error,
    );
    assert_eq!(status_text(&ui), Some("It failed: error: a fatal: b"));
}

/// The mark of a last line without a newline, in the rows of the screen.
fn no_eol_marks(ui: &Ui) -> Vec<String> {
    let screen = ui.screen();
    let marked = screen.lines().filter(|l| l.contains('⏎'));
    marked.map(str::to_owned).collect()
}

/// The mark after a last line without a newline goes at the end of the
/// line, however long that is, and scrolls with it.
#[test]
fn a_very_long_last_line_without_a_newline() {
    for len in [65_530, 65_540, 70_000] {
        let s = Scratch::new();
        s.commit_all("init");
        s.write("big.txt", &"y".repeat(len));
        let mut ui = Ui::open(&s);
        ui.wait_loaded(1);
        ui.wait("the line", |u| u.screen().contains("yyyyyyyy"));
        assert_eq!(no_eol_marks(&ui), [""; 0], "{len}");
        let row = ui.app.detail.rows.iter();
        let row = row
            .clone()
            .position(|r| matches!(r, Row::Line { .. }))
            .expect("line");
        let pane = ui.app.areas.detail.width;
        ui.app.detail.hscroll_by(row, 1_000_000, pane);
        ui.draw();
        let marks = no_eol_marks(&ui);
        assert!(
            marks.len() == 1 && marks[0].contains("yyy ⏎"),
            "{len}: {marks:?}"
        );
    }
}

/// Side by side, only the side without a newline at the end has the mark.
#[test]
fn a_missing_newline_shows_side_by_side() {
    let s = Scratch::new();
    s.write("f.txt", "first\nlast");
    s.commit_all("init");
    s.write("f.txt", "first\nlast\n");
    let mut ui = Ui::open(&s);
    ui.wait_loaded(1);
    ui.key(KeyCode::Char('3'));
    ui.key(KeyCode::Char('t'));
    ui.wait("the rows", |u| {
        u.app
            .detail
            .rows
            .iter()
            .any(|r| matches!(r, Row::Split { .. }))
    });
    let marks = no_eol_marks(&ui);
    assert_eq!(marks.len(), 1, "{}", ui.screen());
    let (left, right) = marks[0].split_once("last ⏎").expect("left side");
    assert!(
        !left.contains("last") && right.contains("last"),
        "{marks:?}"
    );
    assert!(!right.contains('⏎'));
}

/// The dialog for a new branch shows the short id of its commit, also
/// when ids have 64 digits.
#[test]
fn a_new_branch_names_its_commit_by_the_short_id() {
    for s in [Scratch::new(), Scratch::sha256()] {
        write_change(&s);
        let mut ui = Ui::open(&s);
        ui.wait_loaded(2);
        let id = s.sh(&["rev-parse", "HEAD"]).trim().to_owned();
        ui.run_cmd(Cmd::NewBranch(id.as_str().into()));
        ui.draw();
        let screen = ui.screen();
        assert!(screen.contains(&id[..7]), "{screen}");
        assert!(!screen.contains(&id[..20]), "{screen}");
    }
}

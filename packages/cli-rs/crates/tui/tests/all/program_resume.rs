//! The OSC 7577 reports as the terminal gets them. A headless app reports nothing, so the TUI runs in a child process on
//! a pseudo-terminal.

use std::cell::{Cell, RefCell};
use std::process::{Command, ExitStatus};
use std::rc::Rc;
use std::sync::Arc;

use base64::Engine;
use opencode_api::memory::{self, Memory};
use opencode_tui::app::{Launch, run_on};
use opencode_tui::{Args, Deps, Route};
use opentui::pty::Pty;
use opentui::testing::TestApp;
use serde_json::json;

use crate::support::{self, WAIT};

const TOKEN: &str = "dummy-token-replace-me";
const CWD: &str = "/start";
const ENTER_ALT: &str = "\x1b[?1049h";
const LEAVE_ALT: &str = "\x1b[?1049l";

fn routes() -> [Route; 4] {
    let plugin = Route::Plugin { id: "none".to_owned(), name: "none".to_owned() };
    [Route::Home, support::session_route("ses_a"), support::session_route("ses_b"), plugin]
}

/// The command that reopens `route`; none for a plugin's.
fn command(route: &Route) -> Option<Vec<String>> {
    let words = match route {
        Route::Home => vec!["opencode-native"],
        Route::Session { id } => vec!["opencode-native", "--session", &id.0],
        Route::Plugin { .. } => return None,
    };
    Some(words.into_iter().map(str::to_owned).collect())
}

/// The server knows the sessions: the TUI leaves the route of one it cannot read.
fn launch(route: Route, resume_token: Option<String>) -> Launch {
    let mut served: Vec<_> =
        ["ses_a", "ses_b"].iter().flat_map(|id| support::session_routes(&support::session(id, id))).collect();
    served.push(memory::Route::json("GET", "/api/session", 200, &json!({ "data": [], "cursor": {} })));
    let server = Arc::new(Memory::new(served));
    Launch {
        deps: Deps { route, config: support::config(support::still()), ..support::deps(server) },
        args: Args { local: true, cwd: Some(CWD.to_owned()), ..Args::default() },
        keep: Box::new(()),
        plugins: None,
        resume_token,
    }
}

/// Runs the ignored test `name` of this module on a pseudo-terminal, in an environment of its own.
struct Child {
    app: TestApp,
    pty: Pty,
    output: Rc<RefCell<Vec<u8>>>,
    exit: Rc<Cell<Option<ExitStatus>>>,
}

impl Child {
    fn start(name: &str, case: &str) -> Self {
        let app = TestApp::new(80, 24);
        let mut command = Command::new(std::env::current_exe().unwrap());
        command.args(["--exact", &format!("program_resume::{name}"), "--ignored", "--nocapture", "--test-threads=1"]);
        command.env_clear().env("TERM", "xterm-256color").env("CASE", case);
        let (output, exit) = (Rc::new(RefCell::new(Vec::new())), Rc::new(Cell::new(None)));
        let (bytes, status) = (output.clone(), exit.clone());
        let pty = Pty::spawn(&app, command, 80, 24)
            .unwrap()
            .on_output(move |_, chunk| bytes.borrow_mut().extend_from_slice(chunk))
            .on_exit(move |_, exit| status.set(Some(exit)));
        Self { app, pty, output, exit }
    }

    fn text(&self) -> String {
        String::from_utf8_lossy(&self.output.borrow()).into_owned()
    }

    fn wait(&self, what: &str, done: impl Fn() -> bool) {
        assert!(self.app.wait_until(WAIT, done), "{what}: {:?}", self.text());
    }

    /// The output once the child has exited.
    fn finish(&self) -> String {
        self.wait("the child never exited", || self.exit.get().is_some());
        self.text()
    }
}

/// The commands `output` reports, in order, and an empty one for each clear. Every report is signed with the token and
/// names the directory the TUI started in.
fn reports(output: &str) -> Vec<Vec<String>> {
    let decode =
        |text: &str| String::from_utf8(base64::engine::general_purpose::STANDARD.decode(text).unwrap()).unwrap();
    let read = |report: &str| {
        let (body, mac) = report.split_once("\x1b\\").unwrap().0.split_once(":mac=").unwrap();
        assert_eq!(mac, opencode_util::hash::sha256_hex(format!("{body}:{TOKEN}").as_bytes()));
        let value = |key: &str| body.split(':').find_map(|pair| pair.strip_prefix(key));
        if value("clear=").is_some() {
            return Vec::new();
        }
        assert_eq!(value("cwd=").map(decode).as_deref(), Some(CWD));
        value("argv=").unwrap().split(',').map(decode).collect()
    };
    assert!(!output.contains(TOKEN), "the token reached the terminal");
    output.split("\x1b]7577;").skip(1).map(read).collect()
}

/// Every way to reach the running app in two routes and take a third while it runs, with the token given before any of
/// them, or never: the routes shown before `run`, the one shown during it, and how many come before the token.
fn orders() -> Vec<(Vec<Route>, Route, usize)> {
    let routes = routes();
    let pairs = routes.iter().flat_map(|first| routes.iter().map(move |second| vec![first.clone(), second.clone()]));
    let before: Vec<Vec<Route>> = routes.iter().map(|only| vec![only.clone()]).chain(pairs).collect();
    (before.into_iter().enumerate())
        .flat_map(|(index, before)| {
            let during = routes[index % routes.len()].clone();
            (0..=before.len() + 1).map(move |token| (before.clone(), during.clone(), token))
        })
        .collect()
}

/// A report made before the token is lost, whatever is on screen, and the last one made after it goes out when the
/// terminal starts, before any route shown then.
#[test]
fn only_a_report_made_after_the_token_is_kept_until_the_terminal_runs() {
    let output = Child::start("show_routes_around_the_token", "").finish();
    let runs: Vec<&str> = output.split("order\r\n").skip(1).collect();
    let orders = orders();
    assert_eq!(runs.len(), orders.len(), "{output:?}");
    for (run, (before, during, token)) in runs.into_iter().zip(orders) {
        let kept = before.iter().skip(token).filter_map(command).next_back();
        let shown = command(&during).filter(|_| token <= before.len());
        let mut expected: Vec<_> = kept.into_iter().chain(shown).collect();
        let mut seen = reports(run);
        // A route shown again may be reported again.
        expected.dedup();
        seen.dedup();
        assert_eq!(seen, expected, "{before:?}, then {during:?} while running, with the token after {token}");
    }
}

#[test]
#[ignore = "run by only_a_report_made_after_the_token_is_kept_until_the_terminal_runs"]
fn show_routes_around_the_token() {
    for (before, during, token) in orders() {
        println!("order");
        let options = opentui::AppOptions { palette_size: 0, light_theme: None, ..opencode_tui::app::options() };
        let app = opentui::App::new(options).unwrap();
        let give = |app: &opentui::App, shown: usize| {
            if shown == token {
                app.set_program_resume_token(TOKEN.to_owned());
            }
        };
        give(&app, 0);
        run_on(app, launch(before[0].clone(), None), |tui| {
            give(&tui.app, 1);
            for (index, route) in before.iter().enumerate().skip(1) {
                tui.navigate(route.clone());
                give(&tui.app, index + 1);
            }
            let tui = tui.clone();
            tui.app.clone().defer(move |cx| {
                tui.navigate(during);
                cx.quit();
            });
            Ok(())
        })
        .unwrap();
    }
}

/// `run` gives the token before the first route mounts, so every first route is reported. The user's quit clears the
/// report before the terminal is restored; a signal keeps it.
#[test]
fn the_first_route_is_reported_and_only_the_users_quit_clears_it() {
    for (index, route) in routes().iter().enumerate() {
        for quit in [true, false] {
            let child = Child::start("run_the_tui", &index.to_string());
            let first: Vec<_> = command(route).into_iter().collect();
            // From here on the app takes keys and signals, after it sent the report.
            child.wait("the TUI never started", || child.text().contains(ENTER_ALT));
            if quit {
                child.pty.write(b"\x04").unwrap();
            } else {
                child.pty.signal(libc::SIGTERM).unwrap();
            }
            let output = child.finish();
            let running = &output[..output.rfind(LEAVE_ALT).expect("the terminal is restored")];
            let expected: Vec<_> = first.into_iter().chain(quit.then(Vec::new)).collect();
            assert_eq!(reports(running), expected, "{route:?}, quit by the user: {quit}");
            assert_eq!(reports(&output), expected, "a report after the terminal was restored");
        }
    }
}

#[test]
#[ignore = "run by the_first_route_is_reported_and_only_the_users_quit_clears_it"]
fn run_the_tui() {
    let route: usize = std::env::var("CASE").unwrap().parse().unwrap();
    opencode_tui::run(launch(routes()[route].clone(), Some(TOKEN.to_owned()))).unwrap();
}

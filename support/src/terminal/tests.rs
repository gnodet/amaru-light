use super::*;
use nix::{sys::signal::kill, unistd::Pid};

fn shell(script: &str) -> Command {
    program(
        "sh",
        &["-c".to_owned(), script.to_owned()],
        &BTreeMap::new(),
    )
}

async fn ended(terminal: &Terminal) -> View {
    let end = async {
        while terminal.view().end.is_none() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    let ended = tokio::time::timeout(Duration::from_secs(10), end).await;
    assert!(ended.is_ok(), "it did not end: {:?}", terminal.view());
    terminal.view()
}

async fn end_of(script: &str) -> End {
    let terminal = Terminal::start(&mut shell(script), None, None).unwrap();
    ended(&terminal).await.end.unwrap().0
}

#[tokio::test]
async fn says_how_a_command_ended() {
    assert_eq!(end_of("exit 0").await, End::Finished);
    assert_eq!(end_of("exit 3").await, End::Code(3));
    assert_eq!(end_of("kill -9 $$").await, End::Signal);
}

#[tokio::test]
async fn takes_a_line_and_then_stops() {
    let mut command = shell("read code; echo got $code; sleep 60");
    let terminal = Terminal::start(command.stdin(Stdio::piped()), None, None).unwrap();
    terminal.input("abc\r\n").await.unwrap();
    while !terminal.view().output.contains("got abc") {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(terminal.view().end, None);
    terminal.stop();
    assert_eq!(ended(&terminal).await.end.unwrap().0, End::Stopped);
    assert!(terminal.input("late").await.is_err());
}

#[tokio::test]
async fn a_secret_is_masked_and_ends_the_input() {
    let mut command = shell("cat; echo done");
    let terminal = Terminal::start(command.stdin(Stdio::piped()), None, None).unwrap();
    terminal.secret(" key-1 ").await.unwrap();
    assert_eq!(ended(&terminal).await.output, "[key hidden]\ndone\n");
}

#[tokio::test]
async fn an_error_does_not_show_the_variables() {
    let secret = BTreeMap::from([("API_KEY".to_owned(), "hunter2".to_owned())]);
    let mut command = program("/nowhere/cli", &[], &secret);
    let error = Terminal::start(&mut command, None, None).unwrap_err();
    let error = format!("{error:#}");
    assert!(error.starts_with("cannot run /nowhere/cli: "), "{error}");
    assert!(!error.contains("hunter2"), "{error}");
}

#[tokio::test]
async fn a_stop_ends_the_work_after_a_command_too() {
    let then: Then = Box::new(|terminal| {
        Box::pin(async move {
            terminal.append(b"more\n");
            std::future::pending().await
        })
    });
    let terminal = Terminal::start(&mut shell("exit 0"), Some(then), None).unwrap();
    while terminal.view().output.is_empty() {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(terminal.view().end, None);
    terminal.stop();
    let end = ended(&terminal).await.end;
    assert_eq!(end, Some((End::Stopped, String::new())));
}

#[tokio::test]
async fn every_secret_is_masked() {
    let script = "echo long-secret secret; echo short; echo first-line-of-it";
    let terminal = Terminal::start(&mut shell(script), None, None).unwrap();
    terminal.hide(["secret", "", "long-secret", "first-line-of-it\nshort"]);
    let output = ended(&terminal).await.output;
    let hidden = "[key hidden]";
    assert_eq!(output, format!("{hidden} {hidden}\nshort\n{hidden}\n"));
}

#[tokio::test]
async fn a_secret_that_the_limit_cuts_is_hidden() {
    let secret = "0123456789abcdef";
    // The limit falls before the text, on each of its characters, and after it.
    for after in MAX_OUTPUT - 23..=MAX_OUTPUT + 1 {
        let terminal = Terminal::start(&mut shell("exit 0"), None, None).unwrap();
        terminal.hide([secret]);
        ended(&terminal).await;
        terminal.append(format!("first {secret}").as_bytes());
        terminal.append("x".repeat(after).as_bytes());
        let output = terminal.view().output;
        let whole = after + 22 <= MAX_OUTPUT;
        let front = if whole { "first [key hidden]" } else { "" };
        assert_eq!(output.trim_end_matches('x'), front, "{after}");
        assert!(output.len() > MAX_OUTPUT - 23, "{after}");
    }
}

#[tokio::test]
async fn hiding_a_short_secret_does_not_pass_the_limit() {
    let terminal = Terminal::start(&mut shell("exit 0"), None, None).unwrap();
    terminal.hide(["1"]);
    ended(&terminal).await;
    terminal.append("1".repeat(MAX_OUTPUT).as_bytes());
    let output = terminal.view().output;
    assert!(output.len() <= MAX_OUTPUT && output.ends_with("[key hidden]"));
}

/// Colours make the output shorter once they are gone, so the limit is not
/// reached although the front is gone.
#[tokio::test]
async fn the_rest_of_a_secret_at_the_front_is_hidden() {
    let secret = "0123456789abcdef";
    let terminal = Terminal::start(&mut shell("exit 0"), None, None).unwrap();
    terminal.hide([secret]);
    ended(&terminal).await;
    for before in 0..secret.len() {
        terminal.append(secret.as_bytes());
        let colours = "\u{1b}[1m".repeat((MAX_OUTPUT + secret.len() - before) / 4);
        terminal.append(format!("{colours}done").as_bytes());
        let output = terminal.view().output;
        assert!("done".ends_with(output.as_str()), "{before}: {output:?}");
    }
}

/// What is shown of `output` while more can come, and after the end.
async fn shown(secrets: &[&str], output: &str) -> (String, String) {
    let mut command = shell("read never");
    let terminal = Terminal::start(command.stdin(Stdio::piped()), None, None).unwrap();
    terminal.hide(secrets.iter().copied());
    terminal.append(output.as_bytes());
    let running = terminal.view().output;
    terminal.input("").await.unwrap();
    (running, ended(&terminal).await.output)
}

/// Secrets, an output, and what is shown of it while more can come.
const UNFINISHED: [(&[&str], &str, &str); 8] = [
    (&["hunter2"], "key hun", "key "),
    (&["hunter2"], "key hunter2", "key [key hidden]"),
    // It ends as it begins.
    (&["abca"], "key abca", "key [key hidden]"),
    (&["abca"], "key abcabc", "key [key hidden]"),
    (&["abca"], "key abcabca", "key [key hidden]"),
    // One ends as another begins.
    (&["1abc", "cde2"], "key 1abc", "key [key hidden]"),
    (&["1abc", "cde2"], "key 1abcde2", "key [key hidden]"),
    (&["äö"], "key ä", "key "),
];

#[tokio::test]
async fn a_secret_that_is_not_whole_yet_is_not_shown() {
    for (secrets, output, running) in UNFINISHED {
        let found = shown(secrets, output).await;
        assert_eq!(found.0, running, "{output}");
    }
}

/// Nothing more can come, so what looks like the first part of a secret is not.
#[tokio::test]
async fn the_end_of_a_command_shows_the_rest() {
    let found = shown(&["hunter2"], "key hun").await;
    assert_eq!(found.1, "key hun");
    let found = shown(&["abca"], "key abcabc").await;
    assert_eq!(found.1, "key [key hidden]bc");
}

/// Wait until the command, which says its process id first, has ended and
/// `terminal` knows it: the process is there until then.
async fn exited(terminal: &Terminal) {
    let gone = async {
        loop {
            let id = terminal.view().output.trim().parse().ok();
            if id.is_some_and(|id| kill(Pid::from_raw(id), None).is_err()) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    let gone = tokio::time::timeout(Duration::from_secs(10), gone).await;
    assert!(gone.is_ok(), "it did not exit: {:?}", terminal.view());
}

/// The stop comes while the output is still open, which a process that the
/// command left behind holds. Several times, as the order could be a chance.
#[tokio::test]
async fn a_late_stop_does_not_lose_work_that_is_done_at_once() {
    let run = async || {
        let then: Then = Box::new(|_| Box::pin(async { "recorded".to_owned() }));
        let terminal =
            Terminal::start(&mut shell("echo $$; sleep 1 & exit 0"), Some(then), None).unwrap();
        exited(&terminal).await;
        assert_eq!(terminal.view().end, None);
        terminal.stop();
        ended(&terminal).await.end
    };
    let done = Some((End::Finished, "recorded".to_owned()));
    let ends = tokio::join!(run(), run(), run(), run(), run(), run(), run(), run());
    let ends: [_; 8] = ends.into();
    assert_eq!(ends, std::array::from_fn(|_| done.clone()));
}

/// What comes after a command runs only when it went well, and before its end
/// is told.
#[tokio::test]
async fn more_work_follows_only_a_command_that_went_well() {
    let run = async |script| {
        let told = Arc::new(Mutex::new(Vec::new()));
        let news = Arc::clone(&told);
        let tell: Tell = Box::new(move |one| crate::lock(&news).push(one));
        let then: Then = Box::new(|terminal| {
            Box::pin(async move {
                terminal.append(b"more\n");
                "and more".to_owned()
            })
        });
        let terminal = Terminal::start(&mut shell(script), Some(then), Some(tell)).unwrap();
        let view = ended(&terminal).await;
        tokio::time::sleep(Duration::from_millis(50)).await;
        let last = crate::lock(&told).last().copied();
        assert_eq!(last, Some(News::Ended));
        (view.output, view.end.unwrap())
    };
    let done = (End::Finished, "and more".to_owned());
    assert_eq!(run("exit 0").await, ("more\n".to_owned(), done));
    let failed = (End::Code(1), String::new());
    assert_eq!(run("exit 1").await, (String::new(), failed));
}

#[tokio::test]
async fn keeps_the_end_of_a_long_output() {
    let script = "head -c 100000 /dev/zero | tr '\\0' x; echo; echo last";
    let terminal = Terminal::start(&mut shell(script), None, None).unwrap();
    let output = ended(&terminal).await.output;
    assert!(output.len() <= MAX_OUTPUT, "{}", output.len());
    assert!(output.ends_with("x\nlast\n"));
}

#[test]
fn cleans_terminal_output() {
    let raw = "\u{1b}[1;32mOpen\u{1b}[0m \u{1b}]8;;https://x\u{7}link\u{1b}]8;;\u{1b}\\ now\r\nspin\rdone";
    assert_eq!(clean(raw), "Open link now\nspin\ndone");
}

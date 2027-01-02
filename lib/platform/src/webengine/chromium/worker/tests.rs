//! Exercise the profile's command/event loop against real, disposable targets.
use std::time::{Duration, Instant};

use super::*;
use crate::{WebAnswer, WebCall, WebPageEvent, WebScript, WebWorld};

#[track_caller]
fn until(
	profile: &mut Profile<'_>,
	events: &flume::Receiver<Event>,
	accept: impl Fn(Event) -> bool,
) -> bool {
	let mut beforeunload = false;
	let deadline = Instant::now() + Duration::from_secs(10);
	let caller = std::panic::Location::caller();
	loop {
		while let Ok(event) = events.try_recv() {
			if accept(event) {
				return beforeunload;
			}
		}
		let client = profile.client.as_mut().unwrap();
		let message = client.pending.pop_front().unwrap_or_else(|| {
			match client
				.incoming
				.recv_deadline(deadline)
				.unwrap_or_else(|error| panic!("waiting for the event at {caller}: {error}"))
			{
				Incoming::Message(message) => message,
				Incoming::Closed(why) => panic!("{why}"),
			}
		});
		beforeunload |= message["method"] == "Page.javascriptDialogOpening"
			&& message["params"]["type"] == "beforeunload";
		profile.message(message).unwrap();
	}
}

fn eval(id: u64, function: &str) -> Command {
	Command::Call(id, WebCall::Eval {
		function: function.into(),
		args:     "[]".into(),
		frame:    None,
		world:    WebWorld::Page,
	})
}

#[test]
#[ignore = "downloads Chrome for Testing on first use"]
fn real_worker_delivers_input_dialogs_and_navigation_across_target_replacement() {
	let dir = tempfile::tempdir().unwrap();
	let cache = std::env::var_os("STENCIL_TEST_CHROME_CACHE")
		.map_or_else(|| dir.path().join("cache"), std::path::PathBuf::from);
	let exe = install::install_in(&cache).unwrap();
	let page = dir.path().join("page.html");
	std::fs::write(&page, "<!doctype html><input><a href='missing.html'>missing</a>").unwrap();
	let url = url::Url::from_file_path(&page).unwrap();
	let store = dir.path().join("profile");
	let mut profile = Profile {
		dir:     Ok(&store),
		private: false,
		proxy:   None,
		lock:    None,
		client:  Some(Client::new(&exe, &store, None, false).unwrap()),
		tabs:    HashMap::default(),
	};
	let (tx, events) = flume::unbounded();
	let output = Output { events: Some(tx), ..Output::default() };
	profile.command((1, Command::Open(output, None))).unwrap();
	let send = |profile: &mut Profile<'_>, command| profile.command((1, command)).unwrap();
	send(&mut profile, Command::Visible(false));
	send(&mut profile, Command::Mute(true));
	send(&mut profile, Command::Call(1, WebCall::Dialogs(true)));
	send(
		&mut profile,
		Command::Call(
			2,
			WebCall::Scripts(vec![WebScript {
				source:     "window.installed = 'before load';".into(),
				world:      WebWorld::Page,
				all_frames: false,
				at_end:     false,
			}]),
		),
	);
	let loaded = |e| matches!(e, Event::Page(WebPageEvent::Loaded(page)) if page == url.as_str());
	send(&mut profile, Command::Load(url.to_string()));
	until(&mut profile, &events, loaded);
	send(
		&mut profile,
		eval(
			3,
			"() => new Promise(resolve => { const el = document.querySelector('input'); el.focus(); \
			 el.oninput = () => resolve(el.value); })",
		),
	);
	send(&mut profile, Command::Dispatch("Input.insertText", json!({"text":"typed"})));
	until(
		&mut profile,
		&events,
		|e| matches!(e, Event::Answer { call: 3, result: Ok(WebAnswer::Value(Some(text))) } if text == r#""typed""#),
	);

	let disconnect = |profile: &mut Profile<'_>| {
		let target = &profile.tabs[&1].target.as_ref().unwrap().id;
		profile
			.client
			.as_mut()
			.unwrap()
			.post(None, "Target.closeTarget", json!({"targetId":target}))
			.unwrap();
		until(profile, &events, |e| matches!(e, Event::Gone(_)));
	};
	disconnect(&mut profile);
	send(&mut profile, Command::Navigate(WebNav::Reload));
	until(&mut profile, &events, loaded);
	send(&mut profile, Command::Mute(false));
	send(&mut profile, eval(4, "() => confirm('continue?') && window.installed"));
	until(&mut profile, &events, |e| matches!(e, Event::Page(WebPageEvent::Dialog { .. })));
	send(&mut profile, Command::Call(5, WebCall::Dialog { accept: true, text: None }));
	until(
		&mut profile,
		&events,
		|e| matches!(e, Event::Answer { call: 4, result: Ok(WebAnswer::Value(Some(text))) } if text == r#""before load""#),
	);

	disconnect(&mut profile);
	send(&mut profile, Command::Call(6, WebCall::Scripts(Vec::new())));
	send(&mut profile, Command::Call(7, WebCall::Dialogs(false)));
	send(&mut profile, Command::Navigate(WebNav::Reload));
	until(&mut profile, &events, loaded);
	send(&mut profile, eval(8, "() => !window.installed && !confirm('continue?')"));
	until(
		&mut profile,
		&events,
		|e| matches!(e, Event::Answer { call: 8, result: Ok(WebAnswer::Value(Some(text))) } if text == "true"),
	);

	// Chrome suppresses beforeunload prompts without trusted input.
	send(
		&mut profile,
		Command::Dispatch(
			"Input.dispatchKeyEvent",
			json!({"type":"rawKeyDown","key":"a","code":"KeyA","windowsVirtualKeyCode":65}),
		),
	);
	send(
		&mut profile,
		eval(
			9,
			"() => { window.onbeforeunload = () => 'leave?'; document.querySelector('a').click(); }",
		),
	);
	let prompted = until(&mut profile, &events, |e| matches!(e, Event::Failed(_)));
	assert!(prompted, "the navigation must have gone through a beforeunload prompt");
	assert_eq!(profile.tabs[&1].url, url.join("missing.html").unwrap().as_str());
	until(&mut profile, &events, |e| matches!(e, Event::History { back: true, forward: false }));
}

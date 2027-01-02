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

/// A loopback HTTP page in the file fixture runs in its own renderer.
fn cross_site_frame(profile: &mut Profile<'_>, events: &flume::Receiver<Event>) {
	use std::{io::Read as _, net::TcpListener};

	let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
	let url = format!("http://{}/child", listener.local_addr().unwrap());
	let server = Builder::new("child-frame", Qos::User).spawn(move || {
		let (mut stream, _) = listener.accept().unwrap();
		stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
		let mut request = [0; 2048];
		let n = stream.read(&mut request).unwrap();
		assert!(request[..n].starts_with(b"GET /child "));
		stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nConnection: close\r\n\r\n\
			<input type=file multiple><script>window.first = window.installed; webkit.messageHandlers.stencilFrame.postMessage('child')</script>").unwrap();
	}).unwrap();
	let scripts = vec![WebScript {
		source:     "window.installed = document.readyState".into(),
		world:      WebWorld::Page,
		all_frames: true,
		at_end:     false,
	}];
	profile
		.command((2, Command::Call(20, WebCall::Scripts(scripts))))
		.unwrap();
	profile
		.command((
			2,
			eval(
				21,
				&format!(
					"() => {{const f = document.createElement('iframe'); f.src = '{url}'; \
					 document.body.append(f);}}"
				),
			),
		))
		.unwrap();
	until(
		profile,
		events,
		|e| matches!(e, Event::Page(WebPageEvent::Frame { name, main: false, url: child }) if name == "child" && child == url),
	);
	server.join().unwrap();
	let named = |function: &str| WebCall::Eval {
		function: function.into(),
		args:     "[]".into(),
		frame:    Some("child".into()),
		world:    WebWorld::Page,
	};
	profile
		.command((2, Command::Call(22, named("() => window.first"))))
		.unwrap();
	until(
		profile,
		events,
		|e| matches!(e, Event::Answer { call: 22, result: Ok(WebAnswer::Value(Some(text))) } if text == r#""loading""#),
	);
	let call = |profile: &mut Profile<'_>, id, op| {
		profile.command((2, Command::Call(id, op))).unwrap();
	};
	let check = |profile: &mut Profile<'_>, id, function, expected: &str| {
		call(profile, id, named(function));
		until(profile, events, |e| {
			let Event::Answer { call, result } = e else {
				return false;
			};
			if call != id {
				return false;
			}
			let WebAnswer::Value(text) = result.unwrap() else {
				panic!("not a value: {function}")
			};
			assert_eq!(text.as_deref(), Some(expected), "{function}");
			true
		});
	};
	let settings = "() => [navigator.userAgent === 'Changed', matchMedia('print').matches, \
	                matchMedia('(prefers-color-scheme: dark)').matches]";
	call(profile, 25, WebCall::Agent(Some("Changed".into())));
	call(profile, 26, WebCall::Appearance(Some(true)));
	call(profile, 27, WebCall::Media(Some("print".into())));
	check(profile, 28, settings, "[true,true,true]");
	call(profile, 29, WebCall::Agent(None));
	call(profile, 30, WebCall::Appearance(Some(false)));
	call(profile, 31, WebCall::Media(None));
	check(profile, 32, settings, "[false,false,false]");

	call(profile, 33, WebCall::Dialogs(true));
	profile.command((2, Command::Focus(true))).unwrap();
	let choose = |profile: &mut Profile<'_>| {
		check(
			profile,
			39,
			"() => { const i = document.querySelector('input'); i.focus(); return \
			 document.activeElement === i }",
			"true",
		);
		for kind in ["rawKeyDown", "keyUp"] {
			profile
				.command((
					2,
					Command::Dispatch(
						"Input.dispatchKeyEvent",
						json!({"type":kind,"key":" ","code":"Space","windowsVirtualKeyCode":32}),
					),
				))
				.unwrap();
		}
		until(profile, events, |e| {
			matches!(e, Event::Page(WebPageEvent::Chooser { multiple: true, directories: false }))
		});
	};
	let dir = tempfile::tempdir().unwrap();
	let file = dir.path().join("child.txt");
	std::fs::write(&file, "selected").unwrap();
	choose(profile);
	call(profile, 34, WebCall::Files(Some(vec![file])));
	let selection = "() => document.querySelector('input').files[0]?.name";
	check(profile, 35, selection, r#""child.txt""#);
	choose(profile);
	call(profile, 36, WebCall::Files(None));
	check(profile, 37, selection, r#""child.txt""#);
	choose(profile);
	profile
		.command((2, eval(23, "() => document.querySelector('iframe').remove()")))
		.unwrap();
	until(profile, events, |e| matches!(e, Event::Answer { call: 23, result: Ok(_) }));
	call(profile, 24, named("() => window.first"));
	until(profile, events, |e| matches!(e, Event::Answer { call: 24, result: Err(_) }));
	call(profile, 38, WebCall::Files(None));
	until(profile, events, |e| matches!(e, Event::Answer { call: 38, result: Err(_) }));
}

#[test]
#[ignore = "downloads Chrome for Testing on first use"]
fn real_worker_delivers_input_dialogs_and_navigation_across_target_replacement() {
	let dir = tempfile::tempdir().unwrap();
	let cache = std::env::var_os("STENCIL_TEST_CHROME_CACHE")
		.map_or_else(|| dir.path().join("cache"), std::path::PathBuf::from);
	let (exe, _lease) = install::install_in(&cache).unwrap();
	let page = dir.path().join("page.html");
	std::fs::write(
		&page,
		"<!doctype html><input><a href='missing.html'>missing</a><input type=file multiple \
		 style='position:absolute;top:80px;left:0'><input type=file webkitdirectory \
		 style='position:absolute;top:120px;left:0'>",
	)
	.unwrap();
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
	// Policy received while the profile was unavailable must be installed
	// before the first navigation, like a replacement after a crash.
	let mut policy = Box::<super::super::drive::Drive>::default();
	policy.configure_detached(WebCall::Dialogs(true)).unwrap();
	policy
		.configure_detached(WebCall::Scripts(vec![WebScript {
			source:     "window.installed = 'before load';".into(),
			world:      WebWorld::Page,
			all_frames: false,
			at_end:     false,
		}]))
		.unwrap();
	profile
		.command((1, Command::Open { output, inspect: None, policy: Some(policy) }))
		.unwrap();
	let send = |profile: &mut Profile<'_>, command| profile.command((1, command)).unwrap();
	send(&mut profile, Command::Visible(false));
	send(&mut profile, Command::Mute(true));
	let loaded = |e| matches!(e, Event::Page(WebPageEvent::Loaded(page)) if page == url.as_str());
	send(&mut profile, Command::Load(url.to_string()));
	until(&mut profile, &events, loaded);
	// A child frame can go away while its picker owns presentation.
	let session = profile.tabs[&1].target.as_ref().unwrap().session.clone();
	let mut event = |method, params| {
		profile
			.message(json!({
				"sessionId":session, "method":method, "params":params,
			}))
			.unwrap();
	};
	event(
		"Runtime.bindingCalled",
		json!({
			"name":"__stencilView","executionContextId":800,"payload":"{\"picker\":true}",
		}),
	);
	event("Runtime.executionContextDestroyed", json!({"executionContextId":801}));
	assert_eq!(profile.tabs[&1].picker, Some(800));
	profile.message(json!({
		"sessionId":session,"method":"Runtime.executionContextDestroyed","params":{"executionContextId":800},
	})).unwrap();
	assert_eq!(profile.tabs[&1].picker, None);
	for (y, directory) in [(90, false), (130, true)] {
		for kind in ["mousePressed", "mouseReleased"] {
			send(
				&mut profile,
				Command::Dispatch(
					"Input.dispatchMouseEvent",
					json!({"type":kind, "x":12, "y":y, "button":"left", "clickCount":1}),
				),
			);
		}
		until(&mut profile, &events, |event| {
			let Event::Page(WebPageEvent::Chooser { multiple, directories }) = event else {
				return false;
			};
			assert_eq!(directories, directory);
			assert!(directory || multiple);
			true
		});
		send(&mut profile, Command::Call(y, WebCall::Files(None)));
	}
	send(
		&mut profile,
		eval(
			3,
			"() => new Promise(resolve => { const el = document.querySelector('input'); el.focus(); \
			 el.oninput = () => resolve(el.value); })",
		),
	);
	send(
		&mut profile,
		Command::Call(10, WebCall::Input(vec![crate::WebInput::Text("typed".into())])),
	);
	until(
		&mut profile,
		&events,
		|e| matches!(e, Event::Answer { call: 3, result: Ok(WebAnswer::Value(Some(text))) } if text == r#""typed""#),
	);

	send(&mut profile, Command::Size(640, 360, 2.0));
	send(
		&mut profile,
		Command::Call(11, WebCall::Capture {
			rect:   None,
			full:   false,
			scale:  1.0,
			format: crate::ImageEncoding::Png,
		}),
	);
	until(&mut profile, &events, |e| {
		matches!(e, Event::Answer {
			call:   11,
			result: Ok(WebAnswer::Image { width: 640, height: 360, .. }),
		})
	});
	send(&mut profile, Command::Call(12, WebCall::Pdf));
	until(
		&mut profile,
		&events,
		|e| matches!(e,Event::Answer{call:12,result:Ok(WebAnswer::Pdf(bytes))} if bytes.starts_with(b"%PDF-")),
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
	let (tx, sibling) = flume::unbounded();
	let other = Output { id: 2, events: Some(tx), ..Output::default() };
	profile
		.command((2, Command::Open { output: other, inspect: None, policy: None }))
		.unwrap();
	// A rejected initial getFrameTree must not poison later calls.
	let session = std::mem::replace(
		&mut profile
			.tabs
			.get_mut(&2)
			.unwrap()
			.target
			.as_mut()
			.unwrap()
			.session,
		String::from("expired"),
	);
	profile.command((2, eval(16, "() => 1"))).unwrap();
	until(&mut profile, &sibling, |e| matches!(e, Event::Answer { call: 16, result: Err(_) }));
	profile
		.tabs
		.get_mut(&2)
		.unwrap()
		.target
		.as_mut()
		.unwrap()
		.session = session;
	// A recreated view receives the calls queued by Opened before its
	// initial load. The first document must see both overrides.
	profile
		.command((2, Command::Call(17, WebCall::Agent(Some("Reopened".into())))))
		.unwrap();
	profile
		.command((
			2,
			Command::Call(
				18,
				WebCall::Scripts(vec![WebScript {
					source:     "window.initial = [navigator.userAgent, document.readyState];".into(),
					world:      WebWorld::Page,
					all_frames: false,
					at_end:     false,
				}]),
			),
		))
		.unwrap();
	profile
		.command((2, Command::Load(url.to_string())))
		.unwrap();
	until(&mut profile, &sibling, loaded);
	profile
		.command((2, eval(13, "() => window.initial")))
		.unwrap();
	until(
		&mut profile,
		&sibling,
		|e| matches!(e, Event::Answer { call: 13, result: Ok(WebAnswer::Value(Some(text))) } if text == r#"["Reopened","loading"]"#),
	);
	cross_site_frame(&mut profile, &sibling);
	send(&mut profile, eval(4, "() => confirm('continue?') && window.installed"));
	until(&mut profile, &events, |e| matches!(e, Event::Page(WebPageEvent::Dialog { .. })));
	// A paused renderer cannot answer a caret query. Its sibling must
	// stay responsive before we dismiss the blocking dialog.
	send(&mut profile, Command::Caret("return document.title;"));
	profile
		.command((2, eval(14, "() => document.querySelector('a').textContent")))
		.unwrap();
	until(
		&mut profile,
		&sibling,
		|e| matches!(e,Event::Answer{call:14,result:Ok(WebAnswer::Value(Some(text)))} if text==r#""missing""#),
	);
	profile.command((2, Command::Close)).unwrap();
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

	// Wait for the trusted key press to land before navigating: Chrome
	// suppresses beforeunload prompts without transient user activation.
	send(&mut profile, Command::Focus(true));
	send(
		&mut profile,
		Command::Call(
			15,
			WebCall::Input(vec![crate::WebInput::Key {
				down: true,
				key:  "a".into(),
				code: Some("KeyA".into()),
				text: None,
				mods: Default::default(),
			}]),
		),
	);
	until(&mut profile, &events, |e| {
		matches!(e, Event::Answer { call: 15, result: Ok(WebAnswer::Done) })
	});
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

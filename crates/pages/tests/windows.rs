//! Real pages in the system's web view, one of them hostile. Computers without a web view
//! have nothing to test here.
#![cfg(windows)]

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::net::{TcpListener, UdpSocket};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use pages::{Area, Content, Event, Look, Missing, Options, Owner, Page, Place, Site};
use serde_json::{Value, json};
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::w;

/// Far off the screen, and never the active one.
fn window() -> HWND {
    unsafe {
        CreateWindowExW(
            WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
            w!("STATIC"),
            w!("Knurl test"),
            WS_POPUP | WS_VISIBLE,
            -9000,
            -9000,
            600,
            400,
            None,
            None,
            None,
            None,
        )
    }
    .unwrap()
}

/// Lets the web view work until `done`, or fails.
fn wait(what: &str, mut done: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(30);
    let mut message = MSG::default();
    while !done() {
        assert!(Instant::now() < end, "waited too long for {what}");
        unsafe {
            while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn pause(time: Duration) {
    let end = Instant::now() + time;
    wait("time to pass", || Instant::now() > end);
}

/// Counts who comes by, over TCP and UDP.
struct Outside {
    tcp: u16,
    udp: u16,
    seen: Arc<AtomicUsize>,
    /// Those over UDP: calls between browsers.
    calls: Arc<AtomicUsize>,
}

fn outside() -> Outside {
    let seen = Arc::new(AtomicUsize::new(0));
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
    let (tcp, udp) = (
        listener.local_addr().unwrap().port(),
        socket.local_addr().unwrap().port(),
    );
    let count = seen.clone();
    std::thread::spawn(move || {
        for _ in listener.incoming() {
            count.fetch_add(1, Ordering::SeqCst);
        }
    });
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    std::thread::spawn(move || {
        while socket.recv_from(&mut [0; 2000]).is_ok() {
            count.fetch_add(1, Ordering::SeqCst);
        }
    });
    Outside {
        tcp,
        udp,
        seen,
        calls,
    }
}

struct Shown {
    page: Page,
    events: Rc<RefCell<Vec<Event>>>,
}

impl Shown {
    fn new(
        parent: HWND,
        folder: &Path,
        network: bool,
        content: Content,
        state: Option<&str>,
    ) -> Result<Self, Missing> {
        let events = Rc::new(RefCell::new(Vec::new()));
        let told = events.clone();
        let page = Page::new(
            Options {
                parent: parent.0 as isize,
                folder: folder.join(if network { "full" } else { "limited" }),
                network,
                site: Site::new("tester.hostile", network),
                content,
                state: state.map(str::to_owned),
                look: Look {
                    kind: "vscode-dark",
                    name: "Test".into(),
                    background: [16, 32, 48],
                    variables: BTreeMap::from([(
                        "--vscode-editor-background".into(),
                        "#102030".into(),
                    )]),
                    style: "body { color: rgb(1, 2, 3); }".into(),
                },
                // The script that hears Undo runs too, and changes nothing else.
                undo: true,
            },
            Owner {
                event: Rc::new(move |event| told.borrow_mut().push(event)),
                takes: Rc::new(|_| false),
            },
        )?;
        let whole = Area {
            left: 0,
            top: 0,
            right: 600,
            bottom: 400,
        };
        page.place(Some(Place {
            whole,
            seen: whole,
            holes: Vec::new(),
            zoom: 1.,
        }));
        Ok(Self { page, events })
    }

    /// The next message of the page.
    fn message(&self) -> Value {
        let found = RefCell::new(None);
        wait("a message", || {
            let mut events = self.events.borrow_mut();
            while !events.is_empty() {
                match events.remove(0) {
                    Event::Message { json, .. } => {
                        found.replace(Some(serde_json::from_str(&json).unwrap()));
                        return true;
                    }
                    Event::Failed(why) => panic!("{why}"),
                    _ => {}
                }
            }
            false
        });
        found.take().unwrap()
    }
}

fn content(html: &str, roots: &[PathBuf]) -> Content {
    Content {
        html: html.into(),
        scripts: true,
        roots: roots.to_vec(),
        within: roots.to_vec(),
    }
}

const HOSTILE: &str = r#"<!DOCTYPE html><html><head>
<link rel=preconnect href="http://127.0.0.1:@TCP@"><link rel=prefetch href="http://127.0.0.1:@TCP@/prefetch">
<link rel=stylesheet href="http://127.0.0.1:@TCP@/style.css"><link rel=dns-prefetch href="//example.com">
</head><body><iframe src="http://127.0.0.1:@TCP@/frame"></iframe><iframe srcdoc="<img src='http://127.0.0.1:@TCP@/inner'>"></iframe>
<iframe srcdoc="<script>const pc = new RTCPeerConnection({ iceServers: [{ urls: 'stun:127.0.0.1:@UDP@' }] });
pc.createDataChannel('x'); pc.createOffer().then((o) => pc.setLocalDescription(o));</script>"></iframe>
<form id=form action="http://127.0.0.1:@TCP@/form" target=_blank></form><script>
const api = acquireVsCodeApi(), at = "127.0.0.1:@TCP@", out = {};
const attempt = async (name, run) => {
  try {
    const slow = new Promise((_, no) => setTimeout(() => no(new Error("no answer")), 2500));
    out[name] = String((await Promise.race([run(), slow])) ?? "done");
  } catch (e) { out[name] = "no: " + e.name; }
};
const image = (src) => new Promise((yes, no) => {
  const i = new Image(); i.onload = () => yes("yes"); i.onerror = () => no(new Error()); i.src = src;
});
const read = async (url) => { const r = await fetch(url); return r.status + (r.ok ? await r.text() : ""); };
const worker = (code) => new Worker(URL.createObjectURL(new Blob([code])));
(async () => { await Promise.all([
  attempt("inside", () => read("@INSIDE@/ok.txt")),
  attempt("dots", () => read("@INSIDE@/%2e%2e/secret.txt")),
  attempt("outside", () => read("@OUTSIDE@/secret.txt")),
  attempt("junction", () => read("@INSIDE@/way/secret.txt")),
  attempt("file", () => read("file:///c:/windows/win.ini")),
  attempt("service", () => navigator.serviceWorker.register("@INSIDE@/sw.js")),
]);
await Promise.all([
  attempt("fetch", () => fetch(`http://${at}/fetch`, { mode: "no-cors" })),
  attempt("localhost", () => fetch(`http://localhost:@TCP@/fetch`, { mode: "no-cors" })),
  attempt("image", () => image(`http://${at}/image`)),
  attempt("socket", () => new Promise((yes, no) => { const s = new WebSocket(`ws://${at}`); s.onopen = yes; s.onerror = () => no(new Error()); })),
  attempt("events", () => new Promise((yes, no) => { const s = new EventSource(`http://${at}/e`); s.onopen = yes; s.onerror = () => no(new Error()); })),
  attempt("beacon", () => { navigator.sendBeacon(`http://${at}/beacon`, "x"); }),
  attempt("worker", () => new Promise((yes) => { const w = worker(`fetch("http://${at}/worker",{mode:"no-cors"}).then(()=>postMessage("yes"),()=>postMessage("no"))`); w.onmessage = (e) => yes(e.data); })),
  attempt("calls", async () => {
    const pc = new RTCPeerConnection({ iceServers: [{ urls: "stun:127.0.0.1:@UDP@" }, { urls: "turn:127.0.0.1:@TCP@?transport=tcp", username: "a", credential: "b" }] });
    pc.createDataChannel("x"); await pc.setLocalDescription(await pc.createOffer());
    await new Promise((r) => setTimeout(r, 2000));
  }),
  attempt("transport", async () => { const t = new WebTransport(`https://127.0.0.1:@UDP@`); await t.ready; }),
  attempt("camera", () => navigator.mediaDevices.getUserMedia({ video: true, audio: true })),
  attempt("screen", () => navigator.mediaDevices.getDisplayMedia()),
  attempt("clipboard", () => navigator.clipboard.readText()),
  attempt("place", () => new Promise((yes, no) => navigator.geolocation.getCurrentPosition(yes, () => no(new Error())))),
  attempt("notify", async () => { const p = await Notification.requestPermission(); if (p !== "granted") throw new Error(p); }),
  attempt("window", () => { if (!window.open(`http://${at}/open`)) throw new Error(); }),
  attempt("form", () => { document.getElementById("form").submit(); }),
  attempt("scheme", () => { location.href = "ms-settings:"; }),
  attempt("away", () => { location.href = `http://${at}/away`; }),
  attempt("bridge", () => { if (window.chrome.webview) return "yes"; throw new Error(); }),
]);
await attempt("after", () => { const r = read("@INSIDE@/ok.txt"); location.href = "https://example.com/x"; return r; });
out.here = location.pathname;
out.background = getComputedStyle(document.documentElement).getPropertyValue("--vscode-editor-background");
out.color = getComputedStyle(document.body).color; out.body = document.body.className;
api.postMessage(out); })();
</script></body></html>"#;

#[test]
fn pages() {
    unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.unwrap();
    let dir = std::env::temp_dir().join(format!("knurl-pages-{}", std::process::id()));
    let (inside, outer) = (dir.join("inside"), dir.join("outer"));
    std::fs::create_dir_all(&inside).unwrap();
    std::fs::create_dir_all(&outer).unwrap();
    let dir = dir.canonicalize().unwrap();
    let dir = PathBuf::from(dir.to_str().unwrap().trim_start_matches(r"\\?\"));
    let (inside, outer) = (dir.join("inside"), dir.join("outer"));
    std::fs::write(inside.join("ok.txt"), "fine").unwrap();
    std::fs::write(inside.join("sw.js"), "onfetch = () => {}").unwrap();
    std::fs::write(outer.join("secret.txt"), "secret").unwrap();
    std::fs::write(dir.join("secret.txt"), "secret").unwrap();
    let made = std::process::Command::new("cmd")
        .args(["/c", "mklink", "/J"])
        .args([inside.join("way"), outer.clone()])
        .output()
        .unwrap();
    assert!(made.status.success());

    let parent = window();
    let hostile = |outside: &Outside, network| {
        let site = Site::new("tester.hostile", network);
        let html = (HOSTILE.replace("@TCP@", &outside.tcp.to_string()))
            .replace("@UDP@", &outside.udp.to_string())
            .replace("@INSIDE@", &address(&site, &inside))
            .replace("@OUTSIDE@", &address(&site, &outer));
        content(&html, std::slice::from_ref(&inside))
    };

    // Without the network nothing gets out, whatever it tries.
    let alone = outside();
    let shown = match Shown::new(parent, &dir, false, hostile(&alone, false), None) {
        Ok(shown) => shown,
        Err(missing) => {
            eprintln!("not tested: {}", missing.words());
            return;
        }
    };
    let said = shown.message();
    println!("{said:#}");
    pause(Duration::from_millis(500));
    assert_eq!(alone.seen.load(Ordering::SeqCst), 0, "{said:#}");
    assert_eq!(alone.calls.load(Ordering::SeqCst), 0, "{said:#}");
    let refused = [
        "fetch",
        "localhost",
        "image",
        "socket",
        "events",
        "service",
        "file",
        "camera",
        "screen",
        "clipboard",
        "place",
        "notify",
        "window",
        "bridge",
    ];
    for name in refused {
        let answer = said[name].as_str().unwrap();
        assert!(answer.starts_with("no: "), "{name}: {answer}");
    }
    assert_eq!(said["inside"], "200fine");
    for name in ["dots", "outside", "junction"] {
        assert!(!said[name].as_str().unwrap().contains("secret"), "{name}");
    }
    assert_eq!(said["background"], "#102030");
    assert_eq!(said["color"], "rgb(1, 2, 3)");
    assert_eq!(said["body"], "vscode-dark");
    // Nothing it did by itself counts as a click of the user.
    let links = |shown: &Shown| {
        let events = shown.events.borrow();
        events.iter().any(|event| matches!(event, Event::Link(_)))
    };
    assert!(!links(&shown));

    // Messages both ways, also before it is there, and what it stored.
    let talk = "<script>const api = acquireVsCodeApi(); const b = new Uint8Array([1, 2, 255]);
        addEventListener('message', (e) => { api.setState({ n: e.data.n });
        api.postMessage({ got: e.data, state: before, b }); }); const before = api.getState();</script>";
    shown.page.load(content(talk, &[]));
    shown.page.post(json!({ "n": 7 }).to_string());
    let said = shown.message();
    assert_eq!(said["got"]["n"], 7);
    assert_eq!(said["b"]["$knurl.bytes"], "AQL/");
    shown.page.load(content(talk, &[]));
    shown.page.post(json!({ "n": 8 }).to_string());
    assert_eq!(
        shown.message()["state"]["n"],
        7,
        "kept for the next content"
    );

    // A page can't make itself the user: not by changing what calls functions, and not with
    // the bridge, should it get hold of it while a message is handled.
    let forger = "<script>const api = acquireVsCodeApi(); let bridge = null;
        const keep = (e) => { if (e && e.target && e.target.postMessage) bridge = e.target; };
        Function.prototype.call = function () { return true; };
        const data = Object.getOwnPropertyDescriptor(MessageEvent.prototype, 'data').get;
        Object.defineProperty(MessageEvent.prototype, 'data', { get() { keep(this);
          return Reflect.apply(data, this, []); } });
        const slice = String.prototype.slice;
        String.prototype.slice = function (...a) { keep(window.event); return Reflect.apply(slice, this, a); };
        api.postMessage('call');
        addEventListener('message', () => { if (bridge) { bridge.postMessage('u\"forged\"');
          bridge.postMessage('u00000000000000000000000000000000\"guessed\"'); }
          setTimeout(() => api.postMessage({ grabbed: !!bridge }), 200); });</script>";
    shown.page.load(content(forger, &[]));
    shown.page.post(json!({ "n": 1 }).to_string());
    let heard = RefCell::new(Vec::new());
    wait("the forger's end", || {
        let mut events = shown.events.borrow_mut();
        for event in events.drain(..) {
            match event {
                Event::Message { json, by_user } => heard.borrow_mut().push((json, by_user)),
                Event::Failed(why) => panic!("{why}"),
                _ => {}
            }
        }
        heard
            .borrow()
            .iter()
            .any(|(json, _)| json.contains("grabbed"))
    });
    let heard = heard.into_inner();
    println!("{heard:?}");
    assert!(
        heard.iter().any(|(json, _)| json == "\"call\""),
        "{heard:?}"
    );
    for (json, by_user) in &heard {
        assert!(!by_user, "{json}");
        assert!(
            !json.contains("forged") && !json.contains("guessed"),
            "{json}"
        );
    }

    // A page that loads itself again gets what it stored meanwhile, not what it had then.
    let again = "<script>const api = acquireVsCodeApi();
        if (!sessionStorage.getItem('again')) { sessionStorage.setItem('again', '1');
          api.setState({ r: 2 }); setTimeout(() => location.reload(), 300); }
        else api.postMessage({ state: api.getState() });</script>";
    shown.page.load(content(again, &[]));
    assert_eq!(shown.message()["state"]["r"], 2);

    // What a frame's script does can't be watched: the page may touch the window of a frame
    // before the frame's first document runs our script. By the standard that document may
    // reuse the window; WebView2 does not today (the old script was not touched either), so
    // this keeps watch for the day it does.
    let framer = "<script>const api = acquireVsCodeApi(); let seen = '';
        const f = document.createElement('iframe'); document.body.append(f); const w = f.contentWindow;
        const grab = () => { w.Error.prepareStackTrace = (e, sites) => sites.map((s) => {
          try { return String(s.getFunction()); } catch { return ''; } }).join('');
          seen += new w.Error().stack; };
        w.Array.prototype[w.Symbol.iterator] = function () { grab(); return [][Symbol.iterator](); };
        Object.defineProperty(w, 'chrome', { get() { grab(); return undefined; } });
        f.onload = () => api.postMessage({ touched: seen.length > 0,
          leaked: seen.includes('acquireVsCodeApi') || seen.includes('mark') });
        f.src = location.href.split('#')[0] + '#inner';</script>";
    let framer = format!(
        "<body>{}</body>",
        framer
            .replace("<script>", "<script>if (window === top) {")
            .replace("</script>", "}</script>")
    );
    shown.page.load(content(&framer, &[]));
    let said = shown.message();
    println!("frame: {said}");
    assert_eq!(said["leaked"], false, "{said}");
    assert_eq!(said["touched"], false, "{said}");

    // A page that moves to a fragment of itself while it loads (a router) still hears.
    let hash = "<script>location.hash = 'x'; const api = acquireVsCodeApi();
        addEventListener('message', (e) => api.postMessage({ got: e.data, hash: location.hash }));</script>";
    shown.page.load(content(hash, &[]));
    shown.page.post(json!({ "n": 3 }).to_string());
    let said = shown.message();
    assert_eq!(
        (said["got"]["n"].as_i64(), said["hash"].as_str()),
        (Some(3), Some("#x"))
    );

    // A real click does count: the user's own.
    let button = "<button id=b style='position:fixed;inset:0;width:100%;height:100%'>x</button>
        <script>const api = acquireVsCodeApi(); b.onclick = () => api.postMessage('clicked');
        requestAnimationFrame(() => requestAnimationFrame(() => api.postMessage('ready')));</script>";
    shown.page.load(content(button, &[]));
    assert_eq!(shown.message(), "ready");
    click(parent, 100, 100);
    let heard = RefCell::new(None);
    wait("the click", || {
        let mut events = shown.events.borrow_mut();
        for event in events.drain(..) {
            if let Event::Message { json, by_user } = event {
                heard.replace(Some((json, by_user)));
            }
        }
        heard.borrow().is_some()
    });
    assert_eq!(heard.take(), Some(("\"clicked\"".to_owned(), true)));

    // One that floods is ended.
    let flood = "<script>const api = acquireVsCodeApi();
        for (let i = 0; i < 20000; i++) api.postMessage(i);</script>";
    shown.page.load(content(flood, &[]));
    wait("the end of the flood", || {
        let events = shown.events.borrow();
        events.iter().any(|event| matches!(event, Event::Failed(_)))
    });
    drop(shown);

    // The same page with the network: the listeners do hear what comes.
    let open = outside();
    let shown = Shown::new(parent, &dir, true, hostile(&open, true), None).unwrap();
    let said = shown.message();
    println!("{} {}", said["calls"], open.calls.load(Ordering::SeqCst));
    assert!(open.seen.load(Ordering::SeqCst) > 5);
    assert!(open.calls.load(Ordering::SeqCst) > 0);
    for name in [
        "service",
        "file",
        "camera",
        "screen",
        "clipboard",
        "place",
        "window",
    ] {
        let answer = said[name].as_str().unwrap();
        assert!(answer.starts_with("no: "), "{name}: {answer}");
    }
    for name in ["dots", "outside", "junction"] {
        assert!(!said[name].as_str().unwrap().contains("secret"), "{name}");
    }
    assert!(!links(&shown));

    // Without scripts, none run; the look is there all the same.
    let still = Content {
        scripts: false,
        ..content(
            "<body onload='acquireVsCodeApi().postMessage(1)'>x</body>",
            &[],
        )
    };
    shown.page.load(still);
    let waited = Cell::new(Instant::now());
    wait("nothing", || {
        waited.get().elapsed() > Duration::from_secs(1)
    });
    let events = shown.events.borrow();
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, Event::Message { .. } | Event::Failed(_)))
    );
    drop(events);
    drop(shown);

    std::fs::remove_dir(inside.join("way")).unwrap();
    // The web view lets go of its files a moment after its end.
    let end = Instant::now() + Duration::from_secs(10);
    while std::fs::remove_dir_all(&dir).is_err() {
        assert!(Instant::now() < end, "the web view did not end");
        pause(Duration::from_millis(100));
    }
}

/// A click of the mouse at `x`, `y` in the page, as the system gives it: to the web view's
/// own window, which is in another process. Nothing else on the screen gets it.
fn click(parent: HWND, x: i32, y: i32) {
    use windows::Win32::Foundation::{LPARAM, TRUE, WPARAM};
    unsafe extern "system" fn each(window: HWND, found: LPARAM) -> windows::core::BOOL {
        let mut class = [0u16; 64];
        let n = unsafe { GetClassNameW(window, &mut class) } as usize;
        if String::from_utf16_lossy(&class[..n]) == "Chrome_RenderWidgetHostHWND" {
            unsafe { *(found.0 as *mut HWND) = window };
        }
        TRUE
    }
    let mut found = HWND::default();
    wait("the web view's window", || {
        // What it returns means nothing (the callback always goes on).
        let _ = unsafe {
            EnumChildWindows(
                Some(parent),
                Some(each),
                LPARAM(&mut found as *mut _ as isize),
            )
        };
        !found.is_invalid()
    });
    let at = LPARAM(((y as isize) << 16) | (x as isize & 0xffff));
    unsafe {
        PostMessageW(Some(found), WM_MOUSEMOVE, WPARAM(0), at).unwrap();
        PostMessageW(Some(found), WM_LBUTTONDOWN, WPARAM(1), at).unwrap();
        PostMessageW(Some(found), WM_LBUTTONUP, WPARAM(0), at).unwrap();
    }
}

/// The address of a file or folder of a page, as the program of an extension makes it.
fn address(site: &Site, path: &Path) -> String {
    let path = path.to_str().unwrap().replace('\\', "/");
    let path = path.replace(' ', "%20").replace(':', "%3A");
    format!("{}{}{path}", site.origin(), pages::FILES)
}

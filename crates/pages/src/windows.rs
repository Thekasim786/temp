//! Pages in WebView2.
//!
//! All of this happens on the thread of the window: WebView2 calls back through its message
//! loop. Only files are read elsewhere.
//!
//! What has to hold for a page to be safe is asked for when it is made, and a web view that
//! can't do one of it (an old one) shows no page at all.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Condvar, Mutex, Once, PoisonError};
use std::time::{Duration, Instant};

use webview2_com::Microsoft::Web::WebView2::Win32::*;
use webview2_com::*;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CombineRgn, CreateRectRgn, DeleteObject, HBRUSH, HRGN, RGN_DIFF, SetWindowRgn,
};
use windows::Win32::Security::Cryptography::{BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom};
use windows::Win32::System::Com::{CoTaskMemFree, IStream};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::SHCreateMemStream;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HSTRING, Interface as _, PCWSTR, PWSTR, Result, w};

use crate::limits::{self, Meter, Served};
use crate::script;
use crate::site::{Roots, Target, kind_of};
use crate::{Area, Content, Event, Key, Look, Missing, Options, Owner, Place, Site};

/// For all pages. The names after `disable-features` are what the web view would show or ask
/// by itself: menus of its own, and addresses sent to Microsoft to be judged.
const ALWAYS: &str = "--no-first-run --disable-background-networking --disable-quic \
     --disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection,OptimizationHints,\
     MediaRouter,Translate";
/// For pages without the network: no name leads anywhere, everything else goes to a proxy
/// that does not exist (also what is on this computer, which proxies are not asked for
/// otherwise), and calls between browsers may not go around it. That switch has had two
/// names, and an unknown one is ignored without a word: `page.js` takes the calls away too.
const ALONE: &str = "--host-resolver-rules=\"MAP * ~NOTFOUND\" \
     --proxy-server=http://nowhere.invalid:9 --proxy-bypass-list=<-loopback> \
     --webrtc-ip-handling-policy=disable_non_proxied_udp \
     --force-webrtc-ip-handling-policy=disable_non_proxied_udp";

/// The same once more, in the page's own rules.
const ALONE_POLICY: &str = "Content-Security-Policy: connect-src 'self' blob: data:; \
     form-action 'none'; frame-src 'self' blob: data:; worker-src 'self' blob:; \
     webrtc 'block'\r\n";

/// Files were read: look at [`Page::read`].
const WM_READ: u32 = WM_APP + 1;

/// How long after a click in it, or the editor moving the keyboard to it, a page may get
/// the keyboard: word of it comes from the web view's own processes, a moment later.
const GIVEN_FOR: Duration = Duration::from_millis(1500);

thread_local! {
    /// The web views of this thread, one for each folder.
    static ENGINES: RefCell<Vec<Weak<Engine>>> = const { RefCell::new(Vec::new()) };
}

type Waiting = Box<dyn FnOnce(std::result::Result<ICoreWebView2Environment, String>)>;

/// A browser process, for as long as there is a page in it.
struct Engine {
    folder: PathBuf,
    network: bool,
    environment: RefCell<Option<ICoreWebView2Environment>>,
    waiting: RefCell<Vec<Waiting>>,
}

impl Engine {
    fn get(folder: &PathBuf, network: bool) -> Rc<Self> {
        ENGINES.with_borrow_mut(|engines| {
            engines.retain(|engine| engine.strong_count() > 0);
            let known = engines.iter().filter_map(Weak::upgrade);
            if let Some(engine) = known
                .into_iter()
                .find(|e| e.folder == *folder && e.network == network)
            {
                return engine;
            }
            let engine = Rc::new(Self {
                folder: folder.clone(),
                network,
                environment: RefCell::default(),
                waiting: RefCell::default(),
            });
            engines.push(Rc::downgrade(&engine));
            engine
        })
    }

    /// Calls `then` with the web view, started if it is not there.
    fn when_ready(self: &Rc<Self>, then: Waiting) {
        let ready = self.environment.borrow().clone();
        if let Some(environment) = ready {
            return then(Ok(environment));
        }
        let first = self.waiting.borrow().is_empty();
        self.waiting.borrow_mut().push(then);
        if first && let Err(err) = self.start() {
            self.started(Err(words(&err)));
        }
    }

    fn start(self: &Rc<Self>) -> Result<()> {
        let options = CoreWebView2EnvironmentOptions::default();
        let arguments = match self.network {
            true => ALWAYS.to_owned(),
            false => format!("{ALWAYS} {ALONE}"),
        };
        // Safety: the options are not shared yet.
        unsafe {
            options.set_additional_browser_arguments(arguments);
            // Crashes are not reported to Microsoft by us.
            options.set_is_custom_crash_reporting_enabled(true);
            options.set_allow_single_sign_on_using_os_primary_account(false);
        }
        let options: ICoreWebView2EnvironmentOptions = options.into();
        let this = Rc::downgrade(self);
        let done = CreateCoreWebView2EnvironmentCompletedHandler::create(Box::new(
            move |result, environment| {
                // Nobody wants it any more: dropping it ends the processes.
                if let Some(this) = this.upgrade() {
                    let environment = result.and_then(|()| environment.ok_or_else(gone));
                    this.started(environment.map_err(|err| words(&err)));
                }
                Ok(())
            },
        ));
        let folder = HSTRING::from(self.folder.as_path());
        // Safety: called on the window's thread, which GPUI made a single-threaded apartment.
        unsafe {
            CreateCoreWebView2EnvironmentWithOptions(PCWSTR::null(), &folder, &options, &done)
        }
    }

    fn started(&self, environment: std::result::Result<ICoreWebView2Environment, String>) {
        if let Ok(environment) = &environment {
            *self.environment.borrow_mut() = Some(environment.clone());
        }
        let waiting = std::mem::take(&mut *self.waiting.borrow_mut());
        for then in waiting {
            then(environment.clone());
        }
    }
}

fn gone() -> windows::core::Error {
    windows::Win32::Foundation::E_FAIL.into()
}

fn words(err: &windows::core::Error) -> String {
    format!(
        "The system's web view did not start: {} ({:#010x}).",
        err.message().trim_end_matches('.'),
        err.code().0
    )
}

/// The parts of a web view this needs. Asking for the newer ones is what fails on an old one.
#[derive(Clone)]
struct View {
    environment: ICoreWebView2Environment,
    controller: ICoreWebView2Controller,
    core: ICoreWebView2,
}

/// A file on its way to the page.
struct Reading {
    args: ICoreWebView2WebResourceRequestedEventArgs,
    deferral: ICoreWebView2Deferral,
}

struct ReadFile {
    id: u64,
    found: Found,
    kind: &'static str,
}

enum Found {
    Bytes(Vec<u8>),
    Missing,
    /// The page was given more than it may have in that time.
    TooMuch,
}

/// What was read for a page and not given to it yet, shared with the thread that reads.
struct Shelf {
    files: Vec<ReadFile>,
    /// Of the files, together: the reader waits while there are too many.
    bytes: usize,
    served: Served,
    closed: bool,
}

type Shared = Arc<(Mutex<Shelf>, Condvar)>;

/// Those it may show files of, and those they have to be in.
type Folders = Arc<(Vec<PathBuf>, Vec<PathBuf>)>;

struct Wanted {
    id: u64,
    path: PathBuf,
    folders: Folders,
}

struct Inner {
    window: HWND,
    parent: HWND,
    site: Site,
    network: bool,
    /// See [`Options::undo`].
    undo: bool,
    owner: Owner,
    engine: Rc<Engine>,
    view: RefCell<Option<View>>,
    content: RefCell<Content>,
    /// The folders of `content`, for the reader of its files: made once for each content.
    folders: RefCell<Folders>,
    state: RefCell<Option<String>>,
    look: RefCell<Look>,
    /// The document shown now, and whether its scripts run already.
    number: Cell<u32>,
    loaded: Cell<bool>,
    /// Whether the next start of the document is ours (and not the page reloading itself).
    navigating: Cell<bool>,
    /// The navigation to the document shown now: its end is when the page is loaded. Not its
    /// address, which the page may change (`history.replaceState`).
    accepted: Cell<Option<u64>>,
    /// Whether the document was not asked for yet in this navigation: that first time it is
    /// given whatever else the page was given.
    fresh: Cell<bool>,
    /// What the page's script puts before what the user did; new for each document. The one
    /// before holds until the new document is loaded: the old one runs until then.
    mark: RefCell<String>,
    old_mark: RefCell<String>,
    /// The script put into the document.
    script: RefCell<Option<String>>,
    waiting: RefCell<VecDeque<String>>,
    place: RefCell<Option<Place>>,
    meter: RefCell<Meter>,
    reader: RefCell<Option<Sender<Wanted>>>,
    reading: RefCell<HashMap<u64, Reading>>,
    next_file: Cell<u64>,
    shelf: Shared,
    ended: Cell<bool>,
    keyboard: Keyboard,
}

/// Whether the user gave a page the keyboard. A page can take it by itself (a script's
/// `focus()`, or the web view as it loads), and what the user types for the editor would
/// then go to the page. So it keeps the keyboard only when it was given: by a click in it,
/// by the editor ([`Page::take_keyboard`]), or by coming back to the window while the page
/// had it. Otherwise the keyboard goes back to the editor at once.
#[derive(Default)]
struct Keyboard {
    /// When the editor moved the keyboard to the page.
    asked: Cell<Option<Instant>>,
    /// When a mouse button was last pressed over the page (its windows tell ours).
    clicked: Cell<Option<Instant>>,
    /// The page had the keyboard when the user went to another program.
    left_with_window: Cell<bool>,
}

/// What a page that just got the keyboard may show for it. See [`Keyboard`].
#[derive(Clone, Copy, Debug, Default)]
struct Given {
    asked: Option<Instant>,
    clicked: Option<Instant>,
    /// A mouse button is held down over the page now.
    pressing: bool,
    returning: bool,
}

impl Given {
    fn holds(&self, now: Instant) -> bool {
        let lately = |at: Option<Instant>| at.is_some_and(|at| now.duration_since(at) <= GIVEN_FOR);
        self.pressing || self.returning || lately(self.asked) || lately(self.clicked)
    }
}

/// One page. It ends when this is dropped.
pub struct Page {
    inner: Rc<Inner>,
}

impl Page {
    /// Starts to make a page: events tell the rest. It is out of sight until it gets a
    /// place.
    pub fn new(options: Options, owner: Owner) -> std::result::Result<Self, Missing> {
        let mut version = PWSTR::null();
        // Safety: the version is a string of COM's, taken (and freed) right after.
        let found =
            unsafe { GetAvailableCoreWebView2BrowserVersionString(PCWSTR::null(), &mut version) };
        if take_pwstr(version).is_empty() || found.is_err() {
            return Err(Missing::Runtime);
        }
        let parent = HWND(options.parent as _);
        let window = make_window(parent).map_err(|_| Missing::Runtime)?;
        let inner = Rc::new(Inner {
            window,
            parent,
            engine: Engine::get(&options.folder, options.network),
            site: options.site,
            network: options.network,
            undo: options.undo,
            owner,
            view: RefCell::default(),
            folders: RefCell::new(folders_of(&options.content)),
            content: RefCell::new(options.content),
            state: RefCell::new(options.state),
            look: RefCell::new(options.look),
            number: Cell::new(0),
            loaded: Cell::new(false),
            navigating: Cell::new(false),
            accepted: Cell::new(None),
            fresh: Cell::new(false),
            mark: RefCell::default(),
            old_mark: RefCell::default(),
            script: RefCell::default(),
            waiting: RefCell::default(),
            place: RefCell::default(),
            meter: RefCell::new(Meter::new(Instant::now())),
            reader: RefCell::default(),
            reading: RefCell::default(),
            next_file: Cell::new(0),
            shelf: Arc::new((
                Mutex::new(Shelf {
                    files: Vec::new(),
                    bytes: 0,
                    served: Served::new(Instant::now()),
                    closed: false,
                }),
                Condvar::new(),
            )),
            ended: Cell::new(false),
            keyboard: Keyboard::default(),
        });
        // Safety: the window is ours; the pointer is taken out again before `inner` goes.
        unsafe { SetWindowLongPtrW(window, GWLP_USERDATA, Rc::as_ptr(&inner) as isize) };
        let weak = Rc::downgrade(&inner);
        inner.engine.when_ready(Box::new(move |environment| {
            let Some(inner) = weak.upgrade() else {
                return;
            };
            let made = environment.and_then(|e| inner.make(e).map_err(|err| words(&err)));
            if let Err(why) = made {
                inner.fail(why);
            }
        }));
        Ok(Self { inner })
    }

    /// Shows other content, from the start.
    pub fn load(&self, content: Content) {
        *self.inner.folders.borrow_mut() = folders_of(&content);
        *self.inner.content.borrow_mut() = content;
        self.inner.waiting.borrow_mut().clear();
        if let Err(err) = self.inner.load() {
            self.inner.fail(words(&err));
        }
    }

    /// Gives the page a message, as JSON; once it has loaded, if it has not yet.
    pub fn post(&self, json: String) {
        let inner = &self.inner;
        let message = format!("m{json}");
        if inner.loaded.get() {
            return inner.send(&message);
        }
        let mut waiting = inner.waiting.borrow_mut();
        let size: usize = waiting.iter().map(String::len).sum();
        if waiting.len() < limits::WAITING && size + message.len() <= limits::WAITING_BYTES {
            waiting.push_back(message);
        }
    }

    pub fn dress(&self, look: Look) {
        if *self.inner.look.borrow() == look {
            return;
        }
        let message = look.message();
        *self.inner.look.borrow_mut() = look;
        if let Some(view) = self.inner.view() {
            self.inner.paint_behind(&view).ok();
        }
        if self.inner.content.borrow().scripts {
            if self.inner.loaded.get() {
                self.inner.send(&message);
            }
        } else {
            self.inner.dress_still_page();
        }
    }

    /// Puts it somewhere, or out of sight.
    pub fn place(&self, place: Option<Place>) {
        if *self.inner.place.borrow() != place {
            let had_keyboard = place.is_none() && self.has_keyboard();
            *self.inner.place.borrow_mut() = place;
            self.inner.put();
            if had_keyboard {
                self.give_keyboard_back();
            }
        }
    }

    /// Whether key presses go to it now.
    pub fn has_keyboard(&self) -> bool {
        // Safety: only asks. Windows of other processes are answered for too, since the web
        // view's share the input of ours.
        unsafe {
            let focus = GetFocus();
            !focus.is_invalid() && (IsChild(self.inner.window, focus).as_bool())
        }
    }

    pub fn take_keyboard(&self) {
        if self.inner.is_seen()
            && let Some(view) = self.inner.view()
        {
            self.inner.keyboard.asked.set(Some(Instant::now()));
            // Safety: a call into COM on its own thread.
            unsafe {
                view.controller
                    .MoveFocus(COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC)
            }
            .ok();
        }
    }

    pub fn give_keyboard_back(&self) {
        self.inner.give_keyboard_back();
    }

    /// Whether the whole window is minimized.
    pub fn is_window_hidden(&self) -> bool {
        // Safety: only asks.
        unsafe { IsIconic(self.inner.parent) }.as_bool()
    }
}

impl Drop for Page {
    fn drop(&mut self) {
        let had_keyboard = self.has_keyboard();
        self.inner.close();
        if had_keyboard {
            self.give_keyboard_back();
        }
        // Safety: no messages for the window come to `inner` after this.
        unsafe {
            SetWindowLongPtrW(self.inner.window, GWLP_USERDATA, 0);
            DestroyWindow(self.inner.window).ok();
        }
    }
}

impl Inner {
    fn view(&self) -> Option<View> {
        self.view.borrow().clone()
    }

    fn tell(&self, event: Event) {
        if !self.ended.get() {
            (self.owner.event)(event);
        }
    }

    /// Ends the page for a reason.
    fn fail(&self, why: String) {
        self.tell(Event::Failed(why));
        self.close();
    }

    fn close(&self) {
        self.ended.set(true);
        self.loaded.set(false);
        self.reader.take();
        // Unanswered ones end with the page, and the reader stops waiting for room.
        self.reading.borrow_mut().clear();
        let (shelf, room) = &*self.shelf;
        if let Ok(mut shelf) = shelf.lock() {
            shelf.closed = true;
            shelf.files.clear();
        }
        room.notify_all();
        if let Some(view) = self.view.take() {
            // Safety: a call into COM on its own thread.
            unsafe { view.controller.Close() }.ok();
        }
    }

    fn is_seen(&self) -> bool {
        (self.place.borrow().as_ref()).is_some_and(|place| !place.seen.is_empty())
    }

    // ---------------------------------------------------------------------- making it

    fn make(self: &Rc<Self>, environment: ICoreWebView2Environment) -> Result<()> {
        let weak = Rc::downgrade(self);
        let made = environment.clone();
        let done = CreateCoreWebView2ControllerCompletedHandler::create(Box::new(
            move |result, controller| {
                let controller = result.and_then(|()| controller.ok_or_else(gone));
                let Some(this) = weak.upgrade().filter(|this| !this.ended.get()) else {
                    if let Ok(controller) = controller {
                        // Safety: a call into COM on its own thread.
                        unsafe { controller.Close() }.ok();
                    }
                    return Ok(());
                };
                let ready = controller.and_then(|controller| {
                    // Safety: a call into COM on its own thread.
                    let core = unsafe { controller.CoreWebView2() }?;
                    let view = View {
                        environment: made,
                        controller,
                        core,
                    };
                    // Closed with the page from here on, whatever happens.
                    *this.view.borrow_mut() = Some(view.clone());
                    this.limit(&view)?;
                    this.listen(&view)?;
                    this.paint_behind(&view)?;
                    this.put();
                    this.load()
                });
                if let Err(err) = ready {
                    this.fail(words(&err));
                }
                Ok(())
            },
        ));
        // Safety: calls into COM on its own thread; the window is ours and alive.
        unsafe {
            let environment: ICoreWebView2Environment10 = environment.cast()?;
            let options = environment.CreateCoreWebView2ControllerOptions()?;
            // Nothing it stores outlives it: what a page wants to keep, its extension keeps.
            options.SetIsInPrivateModeEnabled(true)?;
            environment.CreateCoreWebView2ControllerWithOptions(self.window, &options, &done)
        }
    }

    /// The color where the page has none, also before it is loaded.
    fn paint_behind(&self, view: &View) -> Result<()> {
        let [red, green, blue] = self.look.borrow().background;
        let color = COREWEBVIEW2_COLOR {
            A: 255,
            R: red,
            G: green,
            B: blue,
        };
        // Safety: a call into COM on its own thread.
        unsafe {
            let controller: ICoreWebView2Controller2 = view.controller.cast()?;
            controller.SetDefaultBackgroundColor(color)
        }
    }

    /// Turns off what a page has no use for here, or what would let it get around the editor.
    fn limit(&self, view: &View) -> Result<()> {
        // Safety: calls into COM on its own thread.
        unsafe {
            let settings: ICoreWebView2Settings8 = view.core.Settings()?.cast()?;
            settings.SetAreDevToolsEnabled(false)?;
            settings.SetAreHostObjectsAllowed(false)?;
            settings.SetAreDefaultScriptDialogsEnabled(false)?;
            settings.SetAreDefaultContextMenusEnabled(false)?;
            settings.SetAreBrowserAcceleratorKeysEnabled(false)?;
            settings.SetIsStatusBarEnabled(false)?;
            settings.SetIsZoomControlEnabled(false)?;
            settings.SetIsPinchZoomEnabled(false)?;
            settings.SetIsSwipeNavigationEnabled(false)?;
            settings.SetIsBuiltInErrorPageEnabled(false)?;
            settings.SetIsPasswordAutosaveEnabled(false)?;
            settings.SetIsGeneralAutofillEnabled(false)?;
            settings.SetIsReputationCheckingRequired(false)?;
            settings.SetIsWebMessageEnabled(true)?;
            let controller: ICoreWebView2Controller4 = view.controller.cast()?;
            controller.SetAllowExternalDrop(false)?;
        }
        Ok(())
    }

    fn listen(self: &Rc<Self>, view: &View) -> Result<()> {
        let View {
            core, controller, ..
        } = view;
        let all = HSTRING::from("*");
        let token = &mut 0i64;
        /// A handler with the page, that does nothing once the page is gone.
        macro_rules! on {
            ($handler:ident, |$this:ident, $args:ident| $body:expr) => {{
                let weak = Rc::downgrade(self);
                $handler::create(Box::new(move |_, args| {
                    let (Some($this), Some($args)) = (weak.upgrade(), args) else {
                        return Ok(());
                    };
                    $body
                }))
            }};
        }
        // Safety: calls into COM on its own thread, with handlers that hold no more than a
        // weak reference; the arguments of events are valid while their handler runs.
        unsafe {
            (core.cast::<ICoreWebView2_22>()?)
                .AddWebResourceRequestedFilterWithRequestSourceKinds(
                    &all,
                    COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL,
                    COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS_ALL,
                )?;
            core.add_WebResourceRequested(
                &on!(WebResourceRequestedEventHandler, |this, args| this
                    .answer(args)),
                token,
            )?;
            core.add_NavigationStarting(
                &on!(NavigationStartingEventHandler, |this, args| {
                    let address = string(|out| args.Uri(out))?;
                    let own = this.site.document(this.number.get());
                    let to = address.split('#').next().unwrap_or_default();
                    if to != own {
                        args.SetCancel(true)?;
                        // One of ours that is not shown (`history.back()`, `href="?x"`) leads
                        // nowhere: nothing to ask the user about.
                        let elsewhere = this.site.target(&address) == Target::Elsewhere;
                        if elsewhere && flag(|out| args.IsUserInitiated(out)) {
                            this.tell(Event::Link(address));
                        }
                    } else {
                        let ours = this.navigating.replace(false);
                        // Not a new document: a fragment of this one (`location.hash`).
                        let new = is_reload(&args) || !address.contains('#');
                        if !ours && new && this.content.borrow().scripts {
                            // The page loads itself again; its script would bring the state
                            // and look it had when it came, and the old mark. Loaded afresh
                            // instead.
                            args.SetCancel(true)?;
                            if let Err(err) = this.load() {
                                this.fail(words(&err));
                            }
                        } else if ours || new {
                            let mut id = 0;
                            this.accepted
                                .set(args.NavigationId(&mut id).ok().map(|()| id));
                        }
                    }
                    Ok(())
                }),
                token,
            )?;
            core.add_FrameNavigationStarting(
                &on!(NavigationStartingEventHandler, |this, args| {
                    let address = string(|out| args.Uri(out))?;
                    if !frame_may_show(&address, &this.site, this.network) {
                        args.SetCancel(true)?;
                    }
                    Ok(())
                }),
                token,
            )?;
            core.add_NewWindowRequested(
                &on!(NewWindowRequestedEventHandler, |this, args| {
                    args.SetHandled(true)?;
                    let address = string(|out| args.Uri(out))?;
                    // One of ours leads nowhere outside the page.
                    let elsewhere = this.site.target(&address) == Target::Elsewhere;
                    if elsewhere && flag(|out| args.IsUserInitiated(out)) {
                        this.tell(Event::Link(address));
                    }
                    Ok(())
                }),
                token,
            )?;
            core.add_PermissionRequested(
                &on!(PermissionRequestedEventHandler, |_this, args| {
                    args.SetState(COREWEBVIEW2_PERMISSION_STATE_DENY)
                }),
                token,
            )?;
            core.cast::<ICoreWebView2_4>()?.add_DownloadStarting(
                &on!(DownloadStartingEventHandler, |_this, args| {
                    args.SetCancel(true)?;
                    args.SetHandled(true)
                }),
                token,
            )?;
            core.cast::<ICoreWebView2_5>()?
                .add_ClientCertificateRequested(
                    &on!(ClientCertificateRequestedEventHandler, |_this, args| {
                        args.SetCancel(true)?;
                        args.SetHandled(true)
                    }),
                    token,
                )?;
            core.cast::<ICoreWebView2_10>()?
                .add_BasicAuthenticationRequested(
                    &on!(BasicAuthenticationRequestedEventHandler, |_this, args| {
                        args.SetCancel(true)
                    }),
                    token,
                )?;
            core.cast::<ICoreWebView2_18>()?
                .add_LaunchingExternalUriScheme(
                    &on!(LaunchingExternalUriSchemeEventHandler, |this, args| {
                        args.SetCancel(true)?;
                        if flag(|out| args.IsUserInitiated(out)) {
                            this.tell(Event::Link(string(|out| args.Uri(out))?));
                        }
                        Ok(())
                    }),
                    token,
                )?;
            // Newer than the rest. Without it the web view asks the user itself which window
            // to show, so a page gets nothing by surprise.
            if let Ok(core) = core.cast::<ICoreWebView2_27>() {
                core.add_ScreenCaptureStarting(
                    &on!(ScreenCaptureStartingEventHandler, |_this, args| {
                        args.SetCancel(true)?;
                        args.SetHandled(true)
                    }),
                    token,
                )?;
            }
            core.cast::<ICoreWebView2_2>()?.add_DOMContentLoaded(
                &on!(DOMContentLoadedEventHandler, |this, args| {
                    let mut id = 0;
                    args.NavigationId(&mut id)?;
                    this.is_loaded(id);
                    Ok(())
                }),
                token,
            )?;
            core.add_WebMessageReceived(
                &on!(WebMessageReceivedEventHandler, |this, args| {
                    // Only the document shown now is heard. The web view sends this event for
                    // the top document alone; checking where it came from is the second lock,
                    // should a frame of another site (or a document being left) reach it.
                    let source = string(|out| args.Source(out))?;
                    let shown = this.number.get();
                    if this.site.target(&source) != Target::Document(shown) {
                        return Ok(());
                    }
                    // Not one of ours: only a page's own bridge can say something else.
                    let Ok(message) = string(|out| args.TryGetWebMessageAsString(out)) else {
                        return Ok(());
                    };
                    this.hear(message);
                    Ok(())
                }),
                token,
            )?;
            core.add_ProcessFailed(
                &on!(ProcessFailedEventHandler, |this, args| {
                    let mut kind = COREWEBVIEW2_PROCESS_FAILED_KIND::default();
                    args.ProcessFailedKind(&mut kind)?;
                    // The others start again by themselves.
                    if kind == COREWEBVIEW2_PROCESS_FAILED_KIND_BROWSER_PROCESS_EXITED
                        || kind == COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED
                    {
                        this.fail("The page's process ended.".into());
                    }
                    Ok(())
                }),
                token,
            )?;
            controller.add_AcceleratorKeyPressed(
                &on!(AcceleratorKeyPressedEventHandler, |this, args| {
                    this.key(&args)
                }),
                token,
            )?;
            let weak = Rc::downgrade(self);
            controller.add_GotFocus(
                &FocusChangedEventHandler::create(Box::new(move |_, _| {
                    if let Some(this) = weak.upgrade() {
                        this.got_keyboard();
                    }
                    Ok(())
                })),
                token,
            )?;
            let weak = Rc::downgrade(self);
            controller.add_LostFocus(
                &FocusChangedEventHandler::create(Box::new(move |_, _| {
                    if let Some(this) = weak.upgrade() {
                        let away = !this.window_is_in_front();
                        this.keyboard.left_with_window.set(away);
                    }
                    Ok(())
                })),
                token,
            )
        }
    }

    // ------------------------------------------------------------------ the keyboard

    /// The page has the keyboard now: it keeps it if the user gave it, see [`Keyboard`].
    fn got_keyboard(&self) {
        let given = Given {
            asked: self.keyboard.asked.take(),
            clicked: self.keyboard.clicked.get(),
            pressing: self.pressed_over(),
            returning: self.keyboard.left_with_window.replace(false),
        };
        if given.holds(Instant::now()) {
            self.tell(Event::Focused);
        } else {
            self.give_keyboard_back();
        }
    }

    fn give_keyboard_back(&self) {
        self.keyboard.left_with_window.set(false);
        // Safety: the parent outlives its children.
        unsafe { SetFocus(Some(self.parent)) }.ok();
    }

    /// Whether a mouse button is down now with the pointer over the page.
    fn pressed_over(&self) -> bool {
        const BUTTONS: [VIRTUAL_KEY; 5] =
            [VK_LBUTTON, VK_RBUTTON, VK_MBUTTON, VK_XBUTTON1, VK_XBUTTON2];
        // Safety: only asks; the window is ours.
        unsafe {
            if !BUTTONS
                .iter()
                .any(|&button| GetAsyncKeyState(i32::from(button.0)) < 0)
            {
                return false;
            }
            let (mut at, mut area) = (Default::default(), RECT::default());
            GetCursorPos(&mut at).is_ok()
                && GetWindowRect(self.window, &mut area).is_ok()
                && (area.left..area.right).contains(&at.x)
                && (area.top..area.bottom).contains(&at.y)
        }
    }

    /// Whether the editor's window is the one in front, which has the keyboard.
    fn window_is_in_front(&self) -> bool {
        // Safety: only asks.
        unsafe { GetAncestor(self.parent, GA_ROOT) == GetForegroundWindow() }
    }

    // ------------------------------------------------------------------- its content

    fn load(self: &Rc<Self>) -> Result<()> {
        let Some(View { core, .. }) = self.view() else {
            // It is still being made, and loads what there is then.
            return Ok(());
        };
        let was_loaded = self.loaded.replace(false);
        self.fresh.set(true);
        // What the document before says of its loading is not for the new one.
        self.accepted.set(None);
        let number = self.number.get().wrapping_add(1);
        self.number.set(number);
        let scripts = self.content.borrow().scripts;
        let address = HSTRING::from(self.site.document(number));
        // Safety: calls into COM on its own thread.
        unsafe {
            core.Settings()?.SetIsScriptEnabled(scripts)?;
            if let Some(old) = self.script.take() {
                core.RemoveScriptToExecuteOnDocumentCreated(&HSTRING::from(old))?;
            }
            if !scripts {
                self.navigating.set(true);
                return core.Navigate(&address);
            }
            let mark = new_mark()?;
            let script = script::for_page(
                &self.look.borrow(),
                self.state.borrow().as_deref(),
                (self.network, self.undo),
                &mark,
            );
            let before = self.mark.replace(mark);
            // The document shown now has this one; one that never came had no clicks.
            if was_loaded {
                *self.old_mark.borrow_mut() = before;
            }
            let weak = Rc::downgrade(self);
            let view = core.clone();
            let done = AddScriptToExecuteOnDocumentCreatedCompletedHandler::create(Box::new(
                move |result, id| {
                    let Some(this) = weak.upgrade() else {
                        return Ok(());
                    };
                    if this.number.get() != number {
                        // Newer content came meanwhile, with a script of its own.
                        return view.RemoveScriptToExecuteOnDocumentCreated(&HSTRING::from(id));
                    }
                    *this.script.borrow_mut() = Some(id);
                    this.navigating.set(true);
                    if let Err(err) = result.and_then(|()| view.Navigate(&address)) {
                        this.fail(words(&err));
                    }
                    Ok(())
                },
            ));
            core.AddScriptToExecuteOnDocumentCreated(&HSTRING::from(script), &done)
        }
    }

    /// Navigation `id` has its document.
    fn is_loaded(&self, id: u64) {
        // The one before may still say so after newer content was asked for: what waits is
        // for the newer one.
        if self.accepted.get() != Some(id) {
            return;
        }
        self.navigating.set(false);
        self.old_mark.borrow_mut().clear();
        if !self.content.borrow().scripts {
            return self.dress_still_page();
        }
        self.loaded.set(true);
        let waiting = std::mem::take(&mut *self.waiting.borrow_mut());
        for message in waiting {
            self.send(&message);
        }
    }

    fn dress_still_page(&self) {
        if let Some(view) = self.view() {
            let script = HSTRING::from(script::for_still_page(&self.look.borrow()));
            let done = ExecuteScriptCompletedHandler::create(Box::new(|_, _| Ok(())));
            // Safety: a call into COM on its own thread.
            unsafe { view.core.ExecuteScript(&script, &done) }.ok();
        }
    }

    fn send(&self, message: &str) {
        if let Some(view) = self.view() {
            // Safety: a call into COM on its own thread.
            unsafe { view.core.PostWebMessageAsString(&HSTRING::from(message)) }.ok();
        }
    }

    /// The page says something: a letter for what it is, then JSON (see `page.js`).
    fn hear(&self, message: String) {
        if !(self.meter.borrow_mut()).take(message.len(), Instant::now()) {
            return self.fail("The page was closed: it sent more than Knurl takes.".into());
        }
        let mut rest = message.chars();
        let event = match rest.next() {
            Some('m') => Event::Message {
                json: rest.as_str().to_owned(),
                by_user: false,
            },
            Some('u') => {
                // Without the mark it was not our script that said so: a page that got hold
                // of the bridge is not believed.
                let rest = rest.as_str();
                let marked = |mark: &RefCell<String>| {
                    let mark = mark.borrow();
                    (!mark.is_empty()).then(|| rest.strip_prefix(mark.as_str()))?
                };
                let Some(json) = marked(&self.mark).or_else(|| marked(&self.old_mark)) else {
                    return;
                };
                Event::Message {
                    json: json.to_owned(),
                    by_user: true,
                }
            }
            // Pressed by the user, which only our script can say.
            Some('r') if self.undo => {
                let rest = rest.as_str();
                let marked = |mark: &RefCell<String>| {
                    let mark = mark.borrow();
                    (!mark.is_empty()).then(|| rest.strip_prefix(mark.as_str()))?
                };
                match marked(&self.mark).or_else(|| marked(&self.old_mark)) {
                    Some("0") => Event::Undo { redo: false },
                    Some("1") => Event::Undo { redo: true },
                    _ => return,
                }
            }
            Some('s') if message.len() <= limits::STATE => {
                *self.state.borrow_mut() = Some(rest.as_str().to_owned());
                Event::State(rest.as_str().to_owned())
            }
            _ => return,
        };
        self.tell(event);
    }

    // --------------------------------------------------------------------- its files

    /// Answers a request, or lets it go to the network if this page has one.
    ///
    /// # Safety
    /// `args` must belong to an event being handled.
    unsafe fn answer(&self, args: ICoreWebView2WebResourceRequestedEventArgs) -> Result<()> {
        // Safety: see above; calls into COM on its own thread.
        unsafe {
            let request = args.Request()?;
            let address = string(|out| request.Uri(out))?;
            let reads = matches!(string(|out| request.Method(out))?.as_str(), "GET" | "HEAD");
            match self.site.target(&address) {
                Target::Elsewhere if self.network => Ok(()),
                Target::Document(number) if reads && number == self.number.get() => {
                    let response = {
                        let content = self.content.borrow();
                        let html = content.html.as_bytes();
                        // Its first time it does not wait for what its files used up.
                        match self.fresh.replace(false) || self.serve(html.len()) {
                            true => self.response(200, html, "text/html; charset=utf-8")?,
                            false => self.response(503, &[], "text/plain")?,
                        }
                    };
                    args.SetResponse(&response)
                }
                // Workers that stay behind a page would answer for it later.
                Target::File(path) if reads && !is_service_worker(&request) => {
                    if self.reading.borrow().len() >= limits::READING {
                        return args.SetResponse(&self.response(503, &[], "text/plain")?);
                    }
                    let id = self.next_file.get();
                    self.next_file.set(id + 1);
                    let deferral = args.GetDeferral()?;
                    let reading = Reading { args, deferral };
                    self.reading.borrow_mut().insert(id, reading);
                    let folders = self.folders.borrow().clone();
                    self.read_file(Wanted { id, path, folders });
                    Ok(())
                }
                _ => args.SetResponse(&self.response(403, &[], "text/plain")?),
            }
        }
    }

    /// Whether the page may be given `bytes` more now.
    fn serve(&self, bytes: usize) -> bool {
        let (shelf, _) = &*self.shelf;
        shelf
            .lock()
            .is_ok_and(|mut shelf| shelf.served.take(bytes as u64, Instant::now()))
    }

    /// Reads a file on another thread, which ends with the page.
    fn read_file(&self, wanted: Wanted) {
        let mut reader = self.reader.borrow_mut();
        let sender = reader.get_or_insert_with(|| {
            let (sender, receiver) = channel::<Wanted>();
            let shelf = self.shelf.clone();
            // A window handle is a number, valid on every thread.
            let window = self.window.0 as isize;
            std::thread::spawn(move || read_files(&receiver, &shelf, window));
            sender
        });
        sender.send(wanted).ok();
    }

    fn take_files(&self) {
        let (shelf, room) = &*self.shelf;
        let files = match shelf.lock() {
            Ok(mut shelf) => {
                shelf.bytes = 0;
                std::mem::take(&mut shelf.files)
            }
            Err(_) => return,
        };
        room.notify_all();
        for file in files {
            let Some(reading) = self.reading.borrow_mut().remove(&file.id) else {
                continue;
            };
            let response = match &file.found {
                Found::Bytes(bytes) => self.response(200, bytes, file.kind),
                Found::Missing => self.response(404, &[], "text/plain"),
                Found::TooMuch => self.response(503, &[], "text/plain"),
            };
            // Safety: calls into COM on its own thread; the arguments live until the
            // deferral is completed.
            unsafe {
                if let Ok(response) = response {
                    reading.args.SetResponse(&response).ok();
                }
                reading.deferral.Complete().ok();
            }
        }
    }

    fn response(
        &self,
        code: i32,
        bytes: &[u8],
        kind: &str,
    ) -> Result<ICoreWebView2WebResourceResponse> {
        let Some(view) = self.view() else {
            return Err(gone());
        };
        let mut headers = format!(
            "Content-Type: {kind}\r\nX-Content-Type-Options: nosniff\r\nCache-Control: no-store\r\n\
             Access-Control-Allow-Origin: {}\r\n",
            self.site.origin()
        );
        // On every answer: documents in frames (SVG) and workers have rules of their own,
        // and the rest pays no heed to them.
        if !self.network {
            headers.push_str(ALONE_POLICY);
        }
        let reason = if code == 200 { w!("OK") } else { w!("Refused") };
        // Safety: the stream copies the bytes; calls into COM on its own thread.
        unsafe {
            let stream: Option<IStream> = SHCreateMemStream(Some(bytes));
            (view.environment).CreateWebResourceResponse(
                stream.as_ref(),
                code,
                reason,
                &HSTRING::from(headers),
            )
        }
    }

    // --------------------------------------------------------------- its place and keys

    /// Moves the page to its place, with what lies above cut out.
    fn put(&self) {
        let place = self.place.borrow().clone();
        let Some(place) = place.filter(|place| !place.seen.is_empty()) else {
            if let Some(view) = self.view() {
                // Safety: a call into COM on its own thread.
                unsafe { view.controller.SetIsVisible(false) }.ok();
            }
            // Safety: the window is ours.
            unsafe {
                let _ = ShowWindow(self.window, SW_HIDE);
            }
            return;
        };
        let Place { whole, seen, .. } = place;
        let (width, height) = (whole.right - whole.left, whole.bottom - whole.top);
        let within = |area: &Area| {
            let area = area.common(&seen);
            Area {
                left: area.left - whole.left,
                top: area.top - whole.top,
                right: area.right - whole.left,
                bottom: area.bottom - whole.top,
            }
        };
        if let Some(view) = self.view() {
            // Safety: calls into COM on its own thread.
            unsafe {
                let bounds = RECT {
                    left: 0,
                    top: 0,
                    right: width,
                    bottom: height,
                };
                view.controller
                    .SetBoundsAndZoomFactor(bounds, place.zoom.clamp(0.25, 5.))
                    .ok();
                view.controller.SetIsVisible(true).ok();
            }
        }
        // Safety: the window is ours. It owns the region from `SetWindowRgn` on; the others
        // are deleted here.
        unsafe {
            let plain = place.holes.is_empty() && seen == whole;
            let region = (!plain).then(|| {
                let region = make_region(within(&seen));
                for hole in &place.holes {
                    let hole = within(hole);
                    if !hole.is_empty() {
                        let cut = make_region(hole);
                        CombineRgn(Some(region), Some(region), Some(cut), RGN_DIFF);
                        let _ = DeleteObject(cut.into());
                    }
                }
                region
            });
            SetWindowRgn(self.window, region, true);
            SetWindowPos(
                self.window,
                Some(HWND_TOP),
                whole.left,
                whole.top,
                width,
                height,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            )
            .ok();
        }
    }

    /// # Safety
    /// `args` must belong to an event being handled.
    unsafe fn key(&self, args: &ICoreWebView2AcceleratorKeyPressedEventArgs) -> Result<()> {
        let mut kind = COREWEBVIEW2_KEY_EVENT_KIND::default();
        let mut code = 0u32;
        let mut status = COREWEBVIEW2_PHYSICAL_KEY_STATUS::default();
        // Safety: see above.
        unsafe {
            args.KeyEventKind(&mut kind)?;
            args.VirtualKey(&mut code)?;
            args.PhysicalKeyStatus(&mut status)?;
        }
        let down = kind == COREWEBVIEW2_KEY_EVENT_KIND_KEY_DOWN
            || kind == COREWEBVIEW2_KEY_EVENT_KIND_SYSTEM_KEY_DOWN;
        let Some(key) = down.then(|| read_key(code as u16)).flatten() else {
            return Ok(());
        };
        if (self.owner.takes)(&key) {
            // Safety: see above.
            unsafe { args.SetHandled(true)? };
            // Once for a key held down: what it does may well open a question.
            if !status.WasKeyDown.as_bool() {
                self.tell(Event::Key(key));
            }
        }
        Ok(())
    }
}

/// The reader of files for one page: one at a time, while the page lasts.
fn read_files(receiver: &Receiver<Wanted>, shared: &Shared, window: isize) {
    let (shelf, room) = &**shared;
    let mut known: Option<(Folders, Roots)> = None;
    for Wanted { id, path, folders } in receiver {
        if known
            .as_ref()
            .is_none_or(|(named, _)| !Arc::ptr_eq(named, &folders))
        {
            known = Some((folders.clone(), Roots::new(&folders.0, &folders.1)));
        }
        let mut found = known.as_ref().and_then(|(_, roots)| roots.find(&path));
        // A folder that was not there may be now: an extension makes its storage late.
        if found.is_none()
            && known
                .as_ref()
                .is_some_and(|(_, roots)| roots.may_have_come(&path))
        {
            known = Some((folders.clone(), Roots::new(&folders.0, &folders.1)));
            found = known.as_ref().and_then(|(_, roots)| roots.find(&path));
        }
        let size = found.as_ref().and_then(|path| std::fs::metadata(path).ok());
        let size = size
            .map(|data| data.len())
            .filter(|size| *size <= limits::FILE);
        let found = match found.zip(size) {
            None => Found::Missing,
            Some((path, size)) => {
                // Room for it first: the editor takes what was read on its own thread. The
                // shelf holds counts only, still right after a panic elsewhere.
                let shelf = shelf.lock().unwrap_or_else(PoisonError::into_inner);
                let full = |shelf: &mut Shelf| {
                    !shelf.closed
                        && shelf.bytes > 0
                        && shelf.bytes as u64 + size > limits::READ_AHEAD
                };
                let mut shelf =
                    (room.wait_while(shelf, full)).unwrap_or_else(PoisonError::into_inner);
                if shelf.closed {
                    return;
                }
                if shelf.served.take(size, Instant::now()) {
                    drop(shelf);
                    let roots = known.as_ref().map(|(_, roots)| roots);
                    (roots.and_then(|roots| read_inside(&path, roots, limits::FILE)))
                        .map_or(Found::Missing, Found::Bytes)
                } else {
                    Found::TooMuch
                }
            }
        };
        let kind = kind_of(&path);
        let mut shelf = shelf.lock().unwrap_or_else(PoisonError::into_inner);
        if shelf.closed {
            return;
        }
        if let Found::Bytes(bytes) = &found {
            shelf.bytes += bytes.len();
        }
        shelf.files.push(ReadFile { id, found, kind });
        drop(shelf);
        // Safety: posting to a window that is gone fails, and that is all.
        unsafe { PostMessageW(Some(HWND(window as _)), WM_READ, WPARAM(0), LPARAM(0)) }.ok();
    }
}

fn folders_of(content: &Content) -> Folders {
    Arc::new((content.roots.clone(), content.within.clone()))
}

/// The file at `path`, if it has no more than `most` bytes (also if it grew meanwhile) and
/// is in `roots` once it is open: a folder swapped for a link since it was found is caught.
fn read_inside(path: &Path, roots: &Roots, most: u64) -> Option<Vec<u8>> {
    use std::io::Read as _;
    let file = std::fs::File::open(path).ok()?;
    if !final_path(&file).is_some_and(|real| roots.holds(&real)) {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(most + 1).read_to_end(&mut bytes).ok()?;
    (bytes.len() as u64 <= most).then_some(bytes)
}

/// Where an open file is, every link followed, as [`std::fs::canonicalize`] says it.
fn final_path(file: &std::fs::File) -> Option<PathBuf> {
    use std::os::windows::ffi::OsStringExt as _;
    use std::os::windows::io::AsRawHandle as _;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::{FILE_NAME_NORMALIZED, GetFinalPathNameByHandleW};
    let mut name = vec![0u16; 512];
    // Twice at most: then with the room it asked for (no path is longer than 32,767).
    for _ in 0..2 {
        // Safety: the handle is open while `file` lives; the length is that of the buffer.
        let length = unsafe {
            GetFinalPathNameByHandleW(
                HANDLE(file.as_raw_handle()),
                &mut name,
                FILE_NAME_NORMALIZED,
            )
        } as usize;
        match length {
            0 => return None,
            n if n < name.len() => {
                return Some(std::ffi::OsString::from_wide(&name[..n]).into());
            }
            n => name.resize(n.min(32_768), 0),
        }
    }
    None
}

/// A mark nobody can guess: 128 random bits, as hex.
fn new_mark() -> Result<String> {
    let mut bytes = [0u8; 16];
    // Safety: the length is that of the buffer.
    unsafe { BCryptGenRandom(None, &mut bytes, BCRYPT_USE_SYSTEM_PREFERRED_RNG) }.ok()?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

/// Whether the page is loaded again from the same address (F5, `location.reload()`).
///
/// # Safety
/// `args` must belong to an event being handled.
unsafe fn is_reload(args: &ICoreWebView2NavigationStartingEventArgs) -> bool {
    let Ok(args) = args.cast::<ICoreWebView2NavigationStartingEventArgs3>() else {
        return false;
    };
    let mut kind = COREWEBVIEW2_NAVIGATION_KIND::default();
    // Safety: see above.
    unsafe { args.NavigationKind(&mut kind) }.is_ok() && kind == COREWEBVIEW2_NAVIGATION_KIND_RELOAD
}

fn is_service_worker(request: &ICoreWebView2WebResourceRequest) -> bool {
    // Safety: a call into COM on its own thread. Unknown counts as yes.
    let headers = unsafe { request.Headers() };
    headers.map_or(true, |headers| {
        flag(|out| unsafe { headers.Contains(w!("Service-Worker"), out) })
    })
}

/// Whether a frame in a page may show `address`. Frames of others have nothing of ours.
fn frame_may_show(address: &str, site: &Site, network: bool) -> bool {
    match address.split(':').next().unwrap_or_default() {
        "about" | "data" | "blob" => true,
        "http" | "https" => network || site.target(address) != Target::Elsewhere,
        _ => false,
    }
}

/// Calls `ask` for a text of COM's.
fn string(ask: impl FnOnce(*mut PWSTR) -> Result<()>) -> Result<String> {
    let mut text = PWSTR::null();
    ask(&mut text)?;
    // A success without a string is an empty one.
    if text.is_null() {
        return Ok(String::new());
    }
    // Safety: a string from COM, ours to free.
    unsafe {
        let words = String::from_utf16_lossy(text.as_wide());
        CoTaskMemFree(Some(text.0 as _));
        Ok(words)
    }
}

fn flag(ask: impl FnOnce(*mut windows::core::BOOL) -> Result<()>) -> bool {
    let mut is = windows::core::BOOL(0);
    ask(&mut is).is_ok() && is.as_bool()
}

unsafe fn make_region(area: Area) -> HRGN {
    // Safety: numbers in, a new region out.
    unsafe { CreateRectRgn(area.left, area.top, area.right, area.bottom) }
}

/// The key `code` with what is held down now, by the names GPUI has.
fn read_key(code: u16) -> Option<Key> {
    // Safety: only asks.
    let held = |key: VIRTUAL_KEY| unsafe { GetKeyState(i32::from(key.0)) } < 0;
    let name = match VIRTUAL_KEY(code) {
        VK_CONTROL | VK_LCONTROL | VK_RCONTROL | VK_MENU | VK_LMENU | VK_RMENU | VK_SHIFT
        | VK_LSHIFT | VK_RSHIFT | VK_LWIN | VK_RWIN | VK_CAPITAL => return None,
        VK_BACK => "backspace".into(),
        VK_TAB => "tab".into(),
        VK_RETURN => "enter".into(),
        VK_ESCAPE => "escape".into(),
        VK_SPACE => "space".into(),
        VK_PRIOR => "pageup".into(),
        VK_NEXT => "pagedown".into(),
        VK_END => "end".into(),
        VK_HOME => "home".into(),
        VK_LEFT => "left".into(),
        VK_UP => "up".into(),
        VK_RIGHT => "right".into(),
        VK_DOWN => "down".into(),
        VK_INSERT => "insert".into(),
        VK_DELETE => "delete".into(),
        key if (VK_F1.0..=VK_F24.0).contains(&key.0) => format!("f{}", key.0 - VK_F1.0 + 1),
        key => {
            // Safety: only asks.
            let char = unsafe { MapVirtualKeyW(u32::from(key.0), MAPVK_VK_TO_CHAR) } & 0x7fff;
            let char = char::from_u32(char).filter(|c| *c > ' ')?;
            char.to_lowercase().collect()
        }
    };
    let (control, alt) = (held(VK_CONTROL), held(VK_MENU));
    // AltGr counts as both, and types a character.
    if control && alt && held(VK_RMENU) {
        return None;
    }
    Some(Key {
        key: name,
        control,
        alt,
        shift: held(VK_SHIFT),
        platform: held(VK_LWIN) || held(VK_RWIN),
    })
}

/// The window a web view lives in: ours, so that it can be moved, cut and hidden without
/// asking the web view.
fn make_window(parent: HWND) -> Result<HWND> {
    static CLASS: Once = Once::new();
    // Safety: a class of our own with a function that fits it, registered once.
    unsafe {
        let module = GetModuleHandleW(None)?.into();
        CLASS.call_once(|| {
            RegisterClassExW(&WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(on_message),
                hInstance: module,
                hbrBackground: HBRUSH::default(),
                lpszClassName: w!("KnurlPage"),
                ..Default::default()
            });
        });
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("KnurlPage"),
            w!(""),
            WS_CHILD | WS_CLIPCHILDREN | WS_CLIPSIBLINGS,
            0,
            0,
            0,
            0,
            Some(parent),
            None,
            Some(module),
            None,
        )
    }
}

unsafe extern "system" fn on_message(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // Safety: null, or the page of this window: it takes the pointer out before it goes,
    // on this same thread.
    let inner = || unsafe { (GetWindowLongPtrW(window, GWLP_USERDATA) as *const Inner).as_ref() };
    if message == WM_READ {
        if let Some(inner) = inner() {
            inner.take_files();
        }
        return LRESULT(0);
    }
    // A mouse button pressed in the web view's windows, which are the system's to tell us.
    let pressed = [
        WM_LBUTTONDOWN,
        WM_RBUTTONDOWN,
        WM_MBUTTONDOWN,
        WM_XBUTTONDOWN,
        WM_POINTERDOWN,
    ];
    if message == WM_PARENTNOTIFY
        && pressed.contains(&(wparam.0 as u32 & 0xffff))
        && let Some(inner) = inner()
    {
        inner.keyboard.clicked.set(Some(Instant::now()));
    }
    // Safety: passed on as it came.
    unsafe { DefWindowProcW(window, message, wparam, lparam) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_is_read_only_if_it_is_inside_once_open() {
        let dir = std::env::temp_dir().join(format!("pages-open-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("in/sub")).unwrap();
        std::fs::create_dir_all(dir.join("out")).unwrap();
        std::fs::write(dir.join("in/sub/a.js"), "in").unwrap();
        std::fs::write(dir.join("out/a.js"), "out").unwrap();
        let roots = Roots::new(&[dir.join("in")], std::slice::from_ref(&dir));
        let found = roots.find(&dir.join("in/sub/a.js")).unwrap();
        assert_eq!(read_inside(&found, &roots, 10).as_deref(), Some(&b"in"[..]));
        assert_eq!(read_inside(&found, &roots, 1), None, "too large");
        // The folder is swapped for a junction out after it was found.
        std::fs::remove_dir_all(dir.join("in/sub")).unwrap();
        let made = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .args([&dir.join("in").join("sub"), &dir.join("out")])
            .output()
            .unwrap();
        assert!(made.status.success());
        assert!(found.is_file());
        assert_eq!(read_inside(&found, &roots, 10), None);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_page_keeps_the_keyboard_only_when_it_was_given() {
        let now = Instant::now();
        let ago = |ms: u64| now.checked_sub(Duration::from_millis(ms));
        assert!(!Given::default().holds(now), "taken by the page itself");
        for given in [
            Given {
                asked: ago(10),
                ..Given::default()
            },
            Given {
                clicked: ago(1_000),
                ..Given::default()
            },
            Given {
                pressing: true,
                ..Given::default()
            },
            Given {
                returning: true,
                ..Given::default()
            },
        ] {
            assert!(given.holds(now), "{given:?}");
        }
        // Long ago, a click or the editor's word no longer counts.
        let late = GIVEN_FOR.as_millis() as u64 + 1;
        assert!(
            !Given {
                asked: ago(late),
                clicked: ago(late),
                ..Given::default()
            }
            .holds(now)
        );
    }

    #[test]
    fn frames_stay_on_the_site_without_the_network() {
        let site = Site::new("a.b", false);
        let own = format!("{}/file/c%3A/a.html", site.origin());
        for (address, alone, network) in [
            (own.as_str(), true, true),
            ("about:srcdoc", true, true),
            ("blob:https://x", true, true),
            ("https://example.com", false, true),
            ("http://localhost:3000", false, true),
            ("file:///c:/a.html", false, false),
            ("ms-settings:", false, false),
        ] {
            assert_eq!(frame_may_show(address, &site, false), alone, "{address}");
            assert_eq!(frame_may_show(address, &site, true), network, "{address}");
        }
    }
}

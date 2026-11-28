//! Permission elements (`<camera>`, `<microphone>`, `<usermedia>`, ...): what a click may make
//! them do. Only the user's click asks for a capability: a script's `click()` or a click event it
//! dispatches requests nothing and ends in `error`; a click before the element has looked the
//! same for the cooldown does nothing; nor does a click on an element that is invalid (opacity
//! 0) or that something covers (html/semantics/permission-element).

use std::cell::RefCell;
use std::rc::Rc;

use pyro_dom::parse::{parse_document, DomRef};
use pyro_dom::Dom;
use pyro_js::{ClassDef, Engine, JsClass, Realm, RealmOptions};
use pyro_webapi::*;

struct TestWindowData {
    page: Rc<PageDom>,
    target: EventTargetData,
}

impl WindowHost for TestWindowData {
    fn page(&self) -> &Rc<PageDom> {
        &self.page
    }
    fn event_target(&self) -> &EventTargetData {
        &self.target
    }
}

struct TestWindow;
impl JsClass for TestWindow {
    const NAME: &'static str = "Window";
    type Data = TestWindowData;
    type Parent = EventTarget;
    fn define(def: &mut ClassDef<Self>) {
        def.upcast(|w: &TestWindowData| &w.target);
        define_members::<TestWindow>(def);
        def.getter("window", |s, _w| Ok(s.global().value()));
    }
}

/// Runs posted tasks only when asked.
#[derive(Default)]
struct Hooks {
    tasks: RefCell<Vec<Box<dyn FnOnce()>>>,
}
impl PageHooks for Hooks {
    fn post_task(&self, task: Box<dyn FnOnce()>) {
        self.tasks.borrow_mut().push(task);
    }
    fn navigate(&self, _: pyro_webapi::NavigationRequest) {}
}

struct Env {
    /// (Drops last: the switch of the process stays on for as long as the test uses the environment.)
    _fake: Option<crate::support::FakeMediaDevices>,
    _engine: Engine,
    page: Rc<PageDom>,
    main: Realm,
    hooks: Rc<Hooks>,
}

struct NoFetch;
impl pyro_render::Fetcher for NoFetch {
    fn fetch(&self, url: String, done: Box<dyn FnOnce(Result<Vec<u8>, String>) + Send>) {
        done(Err(format!("{url}: offline")));
    }
}

fn env(html: &str) -> Env {
    pyro_layout::install(std::sync::Arc::new(NoFetch));
    let engine = Engine::new().expect("engine");
    register(&engine);
    let window_class = engine.register::<TestWindow>();
    let dom: DomRef = Rc::new(RefCell::new(Dom::new()));
    let doc = parse_document(&dom, "http://localhost:5173/app", html);
    dom.borrow_mut().set_document_active(doc, true).unwrap();
    let page = PageDom::new(dom, doc);
    let mut vp = page.viewport();
    vp.width = 1440;
    vp.height = 900;
    page.set_viewport(vp);
    page.layout.borrow_mut().style_mut().discover_style_elements(&page.dom.borrow());
    let hooks = Rc::new(Hooks::default());
    page.set_hooks(Some(hooks.clone()));
    let realm = engine
        .create_realm(RealmOptions { name: "".into(), global_class: Some(window_class), origin: None })
        .expect("realm");
    let key = page.window_target().unwrap_or_else(|| page.create_window_target(page.document()));
    realm
        .set_global_data::<TestWindow>(TestWindowData {
            page: page.clone(),
            target: EventTargetData::window(&page, key),
        })
        .unwrap();
    {
        let s = realm.scope().unwrap();
        install(&s, page.clone()).unwrap();
    }
    Env { _fake: None, _engine: engine, page, main: realm, hooks }
}

impl Env {
    fn eval(&self, src: &str) -> String {
        let s = self.main.scope().unwrap();
        match s.eval(src, Some("test.js"), 1) {
            Ok(v) => v.to_string().unwrap(),
            Err(e) => format!("THROW {}", e.details(&s).text()),
        }
    }
    /// Runs the posted tasks (and those they post) until none is left.
    fn run_tasks(&self) {
        loop {
            let tasks = std::mem::take(&mut *self.hooks.tasks.borrow_mut());
            if tasks.is_empty() {
                return;
            }
            for task in tasks {
                task();
                self.page.after_task();
            }
        }
    }
    fn click_at(&self, x: f64, y: f64) {
        let m = input::MouseInput {
            x,
            y,
            button: input::MouseButton::Left,
            buttons: 1,
            click_count: 1,
            ..Default::default()
        };
        input::dispatch_mouse(&self.page, input::MouseKind::Pressed, &m).unwrap();
        let up = input::MouseInput { buttons: 0, ..m };
        input::dispatch_mouse(&self.page, input::MouseKind::Released, &up).unwrap();
    }
}

/// A camera whose permission the user granted, the click's position (the middle of the element)
/// and an event log of the page.
fn camera_page(extra: &str) -> (Env, f64, f64) {
    let fake = crate::support::FakeMediaDevices::set(true);
    let mut e = env(&format!(
        "<body style='margin:0'><camera id=c style='position:absolute;left:100px;top:100px;{extra}'></camera></body>"
    ));
    e._fake = Some(fake);
    let services = e.page.context_services();
    services.set(None, "camera", PermissionSetting::Granted);
    services.set(None, "microphone", PermissionSetting::Granted);
    e.eval(
        "window.log = [];
         for (const type of ['track', 'error', 'cancel']) c.addEventListener(type, () => log.push(type));
         c.setConstraints({});",
    );
    e.run_tasks();
    input::run_rendering_focus_fixup(&e.page);
    let at = e.eval("(() => { const r = c.getBoundingClientRect(); return [r.x + r.width / 2, r.y + r.height / 2].join(); })()");
    let (x, y) = at.split_once(',').expect("a position");
    (e, x.parse().expect("x"), y.parse().expect("y"))
}

/// The cooldown is half a second of the element looking the same: frames (the rendering update
/// looks at it) before and after the wait.
fn wait_out_the_cooldown(e: &Env) {
    input::run_rendering_focus_fixup(&e.page);
    std::thread::sleep(std::time::Duration::from_millis(650));
    input::run_rendering_focus_fixup(&e.page);
    e.run_tasks();
}

#[test]
fn a_script_click_or_dispatched_click_requests_nothing() {
    let (e, _, _) = camera_page("");
    wait_out_the_cooldown(&e);
    // `click()` is a click that is not the user's: `error`, and nothing was requested.
    assert_eq!(e.eval("c.click(); log.join()"), "error");
    assert_eq!(e.eval("c.error && c.error.name"), "InvalidStateError");
    assert_eq!(e.eval("String(c.track)"), "null");
    // A click event the page dispatches is no more the user's: it may end in an `error`, never in
    // a track or a cancellation.
    e.eval("log.length = 0; c.dispatchEvent(new MouseEvent('click', {bubbles: true})); c.dispatchEvent(new PointerEvent('click'));");
    assert_eq!(e.eval("log.every(type => type === 'error')"), "true");
    assert_eq!(e.eval("String(c.track)"), "null");
    e.page.dispose();
}

#[test]
fn a_click_inside_the_cooldown_does_nothing_and_a_later_one_asks() {
    let (e, x, y) = camera_page("");
    e.click_at(x, y);
    e.run_tasks();
    assert_eq!(e.eval("log.join()"), "", "a click just after the element appeared counts for nothing");
    wait_out_the_cooldown(&e);
    e.click_at(x, y);
    e.run_tasks();
    // Granted: the capture is requested (a track, or an error if the fake devices do not serve it),
    // never a cancellation.
    let log = e.eval("log.join()");
    assert!(log == "track" || log == "error", "a click after the cooldown asks: {log:?}");
    e.page.dispose();
}

#[test]
fn a_click_on_an_invisible_element_does_nothing_and_a_change_restarts_the_cooldown() {
    let (e, x, y) = camera_page("opacity: 0;");
    wait_out_the_cooldown(&e);
    e.click_at(x, y);
    e.run_tasks();
    assert_eq!(e.eval("log.join()"), "", "an element the user cannot see takes no click");
    // Visible again: it counts as new, whatever it had waited.
    e.eval("c.style.opacity = ''");
    input::run_rendering_focus_fixup(&e.page);
    e.click_at(x, y);
    e.run_tasks();
    assert_eq!(e.eval("log.join()"), "", "the cooldown starts again when the element changes");
    wait_out_the_cooldown(&e);
    e.click_at(x, y);
    e.run_tasks();
    let log = e.eval("log.join()");
    assert!(log == "track" || log == "error", "and a click after it asks: {log:?}");
    e.page.dispose();
}

#[test]
fn a_click_on_a_partly_covered_element_does_nothing() {
    let (e, x, y) = camera_page("");
    // A layer over the right part of the element: the click lands on the element itself, but what
    // the user sees there is the layer's.
    e.eval(
        "const r = c.getBoundingClientRect();
         document.body.insertAdjacentHTML('beforeend',
           `<div style=\"position:absolute;left:${r.x + r.width * 0.6}px;top:${r.y - 10}px;width:300px;height:${r.height + 20}px\"></div>`);",
    );
    wait_out_the_cooldown(&e);
    e.click_at(x, y);
    e.run_tasks();
    assert_eq!(e.eval("log.join()"), "", "an element something covers takes no click");
    e.page.dispose();
}

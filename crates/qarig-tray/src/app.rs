//! The tray program: the icon, its menu, and what happens on a click.

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::Context as _;
use qarig_client::home::Home;
use qarig_platform::service::{BackgroundProgram, LOG_DIR_NAME};
use qarig_platform::{DailyLog, DataDirLock, PlatformError, create_private_dir};
use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder, EventLoopProxy, EventLoopWindowTarget};
use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};
use tracing_subscriber::EnvFilter;
use tray_icon::menu::{
    CheckMenuItem, IsMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem, Submenu,
};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

use crate::board::Board;
use crate::hub::{Ask, Login, Told};
use crate::icon::Behind;
use crate::settings::Settings;
use crate::state::{Doing, Said, Status, View};
use crate::text::Lang;
use crate::{hub, icon, os};

/// Held while the tray runs.
const LOCK_FILE_NAME: &str = "tray.lock";

/// What the program reacts to.
#[derive(Debug)]
enum Happened {
    Told(Told),
    /// The icon was clicked.
    Clicked,
    /// The board is wanted, with a job or as it is.
    Open(Option<u64>),
    /// A menu item was chosen.
    Chosen(String),
}

/// Runs what the command line says.
pub fn main() -> ExitCode {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let flag = args.first().and_then(|flag| flag.to_str());
    let result = match (flag, args.get(1)) {
        (None, _) => Home::locate().and_then(|home| run(home, false)),
        (Some("--open"), Some(dir)) => open(at(dir.into())),
        (Some("--forget"), Some(dir)) => {
            let home = at(dir.into());
            os::unregister(&id(&home), &home.dir)
        }
        _ => return ExitCode::from(2),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            tracing::error!("{e:#}");
            ExitCode::FAILURE
        }
    }
}

fn at(dir: PathBuf) -> Home {
    Home {
        dir,
        from_env: true,
    }
}

fn id(home: &Home) -> String {
    home.service_spec(BackgroundProgram::Tray).id()
}

/// Shows the board of the tray that runs, starting it first if it does not.
fn open(home: Home) -> anyhow::Result<()> {
    let id = id(&home);
    if os::ring(&id) {
        return Ok(());
    }
    let service =
        qarig_platform::service::system_service(home.service_spec(BackgroundProgram::Tray))?;
    if service.registered()? && service.start().is_ok() {
        // Through the launcher, which starts it again after a crash.
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            if os::ring(&id) {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    run(home, true)
}

fn log_to(dir: &Path) {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    let file = DailyLog::new(dir.join(LOG_DIR_NAME), BackgroundProgram::Tray.name());
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        .with_ansi(false)
        .with_writer(Mutex::new(file))
        .try_init();
    std::panic::set_hook(Box::new(|panic| tracing::error!("{panic}")));
}

fn run(home: Home, open: bool) -> anyhow::Result<()> {
    anyhow::ensure!(home.dir.is_dir(), "{} does not exist", home.dir.display());
    log_to(&home.dir);
    let spec = home.service_spec(BackgroundProgram::Tray);
    let (id, dir) = (spec.id(), spec.program_dir());
    create_private_dir(&dir)?;
    let _lock = match DataDirLock::acquire(&dir, LOCK_FILE_NAME) {
        Ok(lock) => lock,
        Err(PlatformError::Locked { .. }) => return Ok(()),
        Err(e) => return Err(e.into()),
    };
    if let Err(e) = os::register(&id, &home.dir, &dir) {
        tracing::warn!("no entry in the Start menu, so notifications may not appear: {e:#}");
    }

    let events = EventLoopBuilder::<Happened>::with_user_event().build();
    let proxy = events.create_proxy();
    forward(&proxy);
    let bell = os::Doorbell::new(&id)?;
    std::thread::spawn({
        let proxy = proxy.clone();
        move || while bell.wait() && proxy.send_event(Happened::Open(None)).is_ok() {}
    });
    let (asks, asked) = unbounded_channel();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    std::thread::spawn({
        let (home, proxy) = (home.clone(), proxy.clone());
        move || {
            let tell = |told| proxy.send_event(Happened::Told(told)).is_ok();
            runtime.block_on(hub::follow(home, asked, tell));
        }
    });

    let settings = Settings::read(&dir);
    let mut tray = Tray::new(id, dir, settings, asks, proxy)?;
    tracing::info!("the tray runs");
    if open {
        tray.open(None);
    }
    events.run(move |event, target, flow| {
        *flow = ControlFlow::Wait;
        match event {
            Event::UserEvent(happened) => {
                if tray.on(happened, target) {
                    tray.close();
                    *flow = ControlFlow::Exit;
                }
            }
            Event::WindowEvent {
                window_id, event, ..
            } => tray.on_window(window_id, &event),
            _ => {}
        }
    });
}

/// Clicks on the icon and in its menu come through the event loop.
fn forward(proxy: &EventLoopProxy<Happened>) {
    let clicks = proxy.clone();
    TrayIconEvent::set_event_handler(Some(move |event| {
        if let TrayIconEvent::Click {
            button: MouseButton::Left,
            button_state: MouseButtonState::Up,
            ..
        } = event
        {
            let _ = clicks.send_event(Happened::Clicked);
        }
    }));
    let choices = proxy.clone();
    MenuEvent::set_event_handler(Some(Arc::new(move |event: MenuEvent| {
        let _ = choices.send_event(Happened::Chosen(event.id.0));
    })));
}

struct Tray {
    id: String,
    dir: PathBuf,
    settings: Settings,
    lang: Lang,
    icon: TrayIcon,
    look: (Status, Behind, u32),
    view: View,
    said: Said,
    board: Option<Board>,
    asks: UnboundedSender<Ask>,
    proxy: EventLoopProxy<Happened>,
}

fn picture((status, behind, size): (Status, Behind, u32)) -> anyhow::Result<Icon> {
    Ok(Icon::from_rgba(
        icon::tray(status, behind, size),
        size,
        size,
    )?)
}

impl Tray {
    fn new(
        id: String,
        dir: PathBuf,
        settings: Settings,
        asks: UnboundedSender<Ask>,
        proxy: EventLoopProxy<Happened>,
    ) -> anyhow::Result<Self> {
        let lang = settings
            .language
            .unwrap_or_else(|| Lang::of_user(os::languages()));
        let view = View::default();
        let look = (view.status(), os::taskbar(), os::icon_size());
        let icon = TrayIconBuilder::new()
            .with_icon(picture(look)?)
            // Windows keeps the first text as part of the icon's name for screen readers.
            .with_tooltip("qarig")
            .with_menu(Box::new(menu(lang, &view)?))
            .with_menu_on_left_click(false)
            .build()
            .context("cannot put the icon into the taskbar")?;
        let _ = icon.set_tooltip(Some(lang.tooltip(&view)));
        Ok(Self {
            id,
            dir,
            settings,
            lang,
            icon,
            look,
            view,
            said: Said::default(),
            board: None,
            asks,
            proxy,
        })
    }

    /// Reacts; `true` when the program shall end.
    fn on(&mut self, happened: Happened, target: &EventLoopWindowTarget<Happened>) -> bool {
        match happened {
            Happened::Told(told) => self.on_told(told, target),
            // Without a hub there is no board; the menu says what can be done.
            Happened::Clicked if !self.view.up => self.icon.show_menu(),
            Happened::Clicked => self.open(None),
            Happened::Open(job) => self.open(job),
            Happened::Chosen(item) => return self.on_chosen(&item),
        }
        false
    }

    fn on_told(&mut self, told: Told, target: &EventLoopWindowTarget<Happened>) {
        match told {
            Told::View(view) => {
                self.view = view;
                self.refresh();
                self.announce();
            }
            Told::Tick => {
                self.look();
                self.announce();
                if self.board.as_ref().is_some_and(Board::is_old) {
                    self.log_in_again();
                }
            }
            Told::Back => self.log_in_again(),
            Told::Link(login, Ok(url)) => self.on_link(login, &url, target),
            Told::Link(login, Err(why)) => {
                tracing::warn!("cannot open the board: {why}");
                if login.show {
                    self.say(&self.lang.failed(), &why, None);
                }
            }
            Told::Failed(why) => self.say(&self.lang.failed(), &why, None),
        }
    }

    fn on_link(&mut self, login: Login, url: &str, target: &EventLoopWindowTarget<Happened>) {
        let mut url = format!("{url}&lang={}", self.lang.code());
        if let Some(job) = login.job {
            url.push_str(&format!("&job={job}"));
        }
        if let Some(board) = &mut self.board {
            board.load(&url);
        } else if login.show {
            match Board::open(target, &url, self.settings.window, &self.dir) {
                Ok(board) => self.board = Some(board),
                Err(e) => {
                    // Without WebView2, for example.
                    tracing::warn!("no window for the board, so the browser shows it: {e:#}");
                    os::browse(&url);
                }
            }
        }
        if let Some(board) = self.board.as_ref().filter(|_| login.show) {
            board.show();
        }
    }

    fn on_chosen(&mut self, item: &str) -> bool {
        match item.split_once(':').unwrap_or((item, "")) {
            ("open", "") => self.open(None),
            ("open", job) => self.open(job.parse().ok().filter(|job| *job != 0)),
            ("pause", node) => self.ask(Ask::Pause {
                node: node.to_owned(),
                pause: true,
            }),
            ("resume", node) => self.ask(Ask::Pause {
                node: node.to_owned(),
                pause: false,
            }),
            ("start", _) => self.ask(Ask::Start),
            ("lang", code) => {
                self.lang = if code == Lang::Zh.code() {
                    Lang::Zh
                } else {
                    Lang::En
                };
                self.settings.language = Some(self.lang);
                self.settings.write();
                self.refresh();
                self.log_in_again();
            }
            ("quit", _) => return true,
            _ => {}
        }
        false
    }

    fn on_window(&mut self, id: tao::window::WindowId, event: &WindowEvent<'_>) {
        let Some(board) = self.board.as_mut().filter(|board| board.id() == id) else {
            return;
        };
        match event {
            WindowEvent::CloseRequested => self.close(),
            WindowEvent::Moved(_) | WindowEvent::Resized(_) => board.moved(),
            _ => {}
        }
    }

    /// Closes the board's window and remembers where it was.
    fn close(&mut self) {
        if let Some(board) = self.board.take() {
            self.settings.window = board.place();
            self.settings.write();
        }
    }

    fn ask(&self, ask: Ask) {
        let _ = self.asks.send(ask);
    }

    /// Shows the board: as it is, or with `job`.
    fn open(&self, job: Option<u64>) {
        match &self.board {
            Some(board) if job.is_none() => board.show(),
            _ => self.ask(Ask::Login(Login { job, show: true })),
        }
    }

    /// Loads the open board again, with the job it shows.
    fn log_in_again(&self) {
        if let Some(board) = &self.board {
            let job = board.job();
            self.ask(Ask::Login(Login { job, show: false }));
        }
    }

    /// Shows the present view.
    fn refresh(&mut self) {
        self.look();
        let _ = self.icon.set_tooltip(Some(self.lang.tooltip(&self.view)));
        match menu(self.lang, &self.view) {
            Ok(menu) => self.icon.set_menu(Some(Box::new(menu))),
            Err(e) => tracing::warn!("cannot build the menu: {e:#}"),
        }
    }

    /// Draws the icon again if anything about it changed.
    fn look(&mut self) {
        let look = (self.view.status(), os::taskbar(), os::icon_size());
        if look == self.look {
            return;
        }
        let set = picture(look).and_then(|picture| Ok(self.icon.set_icon(Some(picture))?));
        match set {
            Ok(()) => self.look = look,
            Err(e) => tracing::warn!("cannot change the icon: {e:#}"),
        }
    }

    fn announce(&mut self) {
        for need in self.said.news(&self.view, Instant::now()) {
            let (title, text) = self.lang.need(&need);
            self.say(&title, &text, Some(need.job).filter(|job| *job != 0));
        }
    }

    fn say(&self, title: &str, text: &str, job: Option<u64>) {
        let proxy = self.proxy.clone();
        let opened = move || {
            if job.is_some() {
                let _ = proxy.send_event(Happened::Open(job));
            }
        };
        if let Err(e) = os::notify(&self.id, title, text, opened) {
            tracing::warn!("{e:#}");
        }
    }
}

fn item(id: &str, text: impl AsRef<str>) -> MenuItem {
    // `&` marks a key in menus.
    MenuItem::with_id(id, text.as_ref().replace('&', "&&"), true, None)
}

fn menu(lang: Lang, view: &View) -> anyhow::Result<Menu> {
    let menu = Menu::new();
    let line = PredefinedMenuItem::separator;
    if view.up {
        for need in &view.needs {
            let (title, text) = lang.need(need);
            menu.append(&item(
                &format!("open:{}", need.job),
                format!("{title} · {text}"),
            ))?;
        }
        if !view.needs.is_empty() {
            menu.append(&line())?;
        }
        menu.append(&item("open", lang.open()))?;
        let online = view
            .machines
            .iter()
            .filter(|machine| machine.doing != Doing::Offline)
            .count();
        let machines = Submenu::new(lang.machines(online), !view.machines.is_empty());
        for machine in &view.machines {
            let (id, text) = if machine.paused {
                ("resume", lang.resume())
            } else {
                ("pause", lang.pause())
            };
            let name = lang.machine(machine).replace('&', "&&");
            let one = Submenu::new(name, true);
            one.append(&item(&format!("{id}:{}", machine.name), text))?;
            machines.append(&one)?;
        }
        menu.append(&machines)?;
    } else {
        menu.append(&item("start", lang.start()))?;
    }
    menu.append(&line())?;
    let languages = [(Lang::Zh, "中文"), (Lang::En, "English")].map(|(of, name)| {
        CheckMenuItem::with_id(format!("lang:{}", of.code()), name, true, of == lang, None)
    });
    let languages: Vec<&dyn IsMenuItem> = languages.iter().map(|item| item as _).collect();
    menu.append(&Submenu::with_items(Lang::language(), true, &languages)?)?;
    menu.append(&item("quit", lang.quit()))?;
    Ok(menu)
}

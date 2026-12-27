//! The board in a window of its own. Closing it frees everything it used; the tray stays.

use std::path::Path;
use std::time::{Duration, Instant};

use tao::dpi::{LogicalSize, PhysicalPosition, PhysicalSize};
use tao::event_loop::EventLoopWindowTarget;
use tao::window::{Icon, Window, WindowBuilder, WindowId};
use url::Url;
use wry::{NewWindowResponse, WebContext, WebView, WebViewBuilder};

use crate::settings::Place;
use crate::{icon, os};

/// The board's session ends after a day.
const SESSION: Duration = Duration::from_secs(20 * 60 * 60);

/// How much of a window has to be on some screen for its place to be used again.
const VISIBLE: i32 = 80;

/// The window.
pub struct Board {
    // Dropped in this order: the page before the window it is in.
    page: WebView,
    _context: WebContext,
    window: Window,
    logged_in: Instant,
    /// The place it had when it did not fill the screen.
    normal: Option<Place>,
}

impl Board {
    /// Opens the window on `url`, which logs it in.
    pub fn open<T>(
        target: &EventLoopWindowTarget<T>,
        url: &str,
        place: Option<Place>,
        dir: &Path,
    ) -> anyhow::Result<Self> {
        // What the board was designed for, or what the screen has room for.
        let room = target.primary_monitor().map_or((1440.0, 900.0), |monitor| {
            let size = monitor.size().to_logical::<f64>(monitor.scale_factor());
            (size.width * 0.9, size.height * 0.85)
        });
        let size = LogicalSize::new(room.0.min(1440.0), room.1.min(900.0));
        let mut builder = WindowBuilder::new()
            .with_title("qarig")
            .with_inner_size(size)
            .with_min_inner_size(LogicalSize::new(400.0, 400.0))
            .with_window_icon(Icon::from_rgba(icon::app(32), 32, 32).ok());
        let place = place.filter(|place| {
            target.available_monitors().any(|monitor| {
                let (at, size) = (monitor.position(), monitor.size());
                let width = i32::try_from(place.width).unwrap_or(i32::MAX);
                place.x.saturating_add(width) >= at.x + VISIBLE
                    && place.x <= at.x + size.width as i32 - VISIBLE
                    && place.y >= at.y - VISIBLE / 4
                    && place.y <= at.y + size.height as i32 - VISIBLE
            })
        });
        if let Some(place) = place {
            builder = builder
                .with_position(PhysicalPosition::new(place.x, place.y))
                .with_inner_size(PhysicalSize::new(place.width, place.height))
                .with_maximized(place.maximized);
        }
        let window = builder.build(target)?;
        // Only the board. Links in it, also those in an agent's text, go to the browser.
        let origin = Url::parse(url)?.origin();
        let own = move |to: &str| {
            to == "about:blank" || Url::parse(to).is_ok_and(|to| to.origin() == origin)
        };
        let mut context = WebContext::new(Some(dir.join("webview")));
        let page = WebViewBuilder::new_with_web_context(&mut context)
            .with_url(url)
            .with_navigation_handler(move |to| {
                let stay = own(&to);
                if !stay {
                    os::browse(&to);
                }
                stay
            })
            .with_new_window_req_handler(|to, _| {
                os::browse(&to);
                NewWindowResponse::Deny
            })
            .with_devtools(false)
            .build(&window)?;
        let mut board = Self {
            page,
            _context: context,
            window,
            logged_in: Instant::now(),
            normal: place,
        };
        board.moved();
        Ok(board)
    }

    /// The window's id.
    pub fn id(&self) -> WindowId {
        self.window.id()
    }

    /// Opens another `url` that logs it in.
    pub fn load(&mut self, url: &str) {
        self.logged_in = Instant::now();
        if let Err(e) = self.page.load_url(url) {
            tracing::warn!("cannot load the board: {e}");
        }
    }

    /// Brings the window to the front.
    pub fn show(&self) {
        self.window.set_minimized(false);
        self.window.set_focus();
        let _ = self.page.focus();
    }

    /// The job the board shows.
    pub fn job(&self) -> Option<u64> {
        let url = Url::parse(&self.page.url().ok()?).ok()?;
        url.query_pairs()
            .find(|(name, _)| name == "job")
            .and_then(|(_, job)| job.parse().ok())
    }

    /// Whether the board has to be logged in again soon.
    pub fn is_old(&self) -> bool {
        self.logged_in.elapsed() >= SESSION
    }

    /// Notes the window's place, after it was moved or resized.
    pub fn moved(&mut self) {
        if self.window.is_maximized() || self.window.is_minimized() {
            return;
        }
        if let Ok(at) = self.window.outer_position() {
            let size = self.window.inner_size();
            self.normal = Some(Place {
                x: at.x,
                y: at.y,
                width: size.width,
                height: size.height,
                maximized: false,
            });
        }
    }

    /// Where the window is, for the next time.
    pub fn place(&self) -> Option<Place> {
        self.normal.map(|place| Place {
            maximized: self.window.is_maximized(),
            ..place
        })
    }
}

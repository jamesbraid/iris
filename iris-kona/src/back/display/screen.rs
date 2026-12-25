//! The window the board shows the guest: what `GfxDisplay` hands out. The
//! machine keeps a clone of the `Arc` and returns it from `get_display`.

use super::tables::Tables;
use super::Picture;
use crate::traits::CyclesPtr;
use crate::status::MachineStatus;
use crate::display::HeadHandle;
use crate::gfx_display::GfxDisplay;
use parking_lot::Mutex;
use std::sync::Arc;

/// What a display shows: the tables, its channel and that channel's picture.
struct Source {
    tables: Arc<Mutex<Tables>>,
    channel: usize,
    picture: Arc<Mutex<Picture>>,
}

/// The window the board shows the guest: what `GfxDisplay` hands out. Its
/// screen, renderer slot and frame requests are a head of the machine's
/// display refresh thread (`crate::display`), made when first needed, from
/// the status source the display has by then.
pub struct Display {
    head: std::sync::OnceLock<Arc<HeadHandle>>,
    /// The status source the head was made from, kept so its refresh thread
    /// lives as long as the display.
    home: Mutex<Option<Arc<MachineStatus>>>,
    status: Mutex<Arc<MachineStatus>>,
    source: std::sync::OnceLock<Source>,
}

impl Display {
    pub fn new(status: Arc<MachineStatus>) -> Display {
        Display { head: std::sync::OnceLock::new(), home: Mutex::new(None), status: Mutex::new(status), source: std::sync::OnceLock::new() }
    }

    /// The machine's status-bar inputs, known once the machine is.
    pub fn set_status(&self, status: Arc<MachineStatus>) {
        if let Some(head) = self.head.get() {
            head.set_status(status.clone());
        }
        *self.status.lock() = status;
    }

    /// The display shows `channel`, as `picture` says.
    pub fn set_source(&self, tables: Arc<Mutex<Tables>>, channel: usize, picture: Arc<Mutex<Picture>>) {
        let _ = self.source.set(Source { tables, channel, picture });
    }

    /// A display with no machine behind it, for tests.
    pub fn detached() -> Display {
        Display::new(MachineStatus::new(Arc::default(), Arc::default()))
    }

    pub fn head(&self) -> &Arc<HeadHandle> {
        self.head.get_or_init(|| {
            let status = self.status.lock().clone();
            *self.home.lock() = Some(status.clone());
            let refresh = status.refresh().clone();
            refresh.head(status)
        })
    }
}

impl GfxDisplay for Display {
    fn head(&self) -> &Arc<HeadHandle> { Display::head(self) }
    fn cycles(&self) -> CyclesPtr { self.status.lock().cycles() }
    fn hw_cursor(&self) -> Option<crate::gfx_display::HwCursor> {
        let Source { tables, channel, picture } = self.source.get()?;
        let corner = match *picture.lock() {
            Picture::Whole => (0, 0),
            Picture::Part(p) => (p.x as i32, p.y as i32),
            Picture::Black(..) => return None,
        };
        // Read live from the registers, not from the last composed frame.
        tables.lock().snapshot().hw_cursor(*channel, corner)
    }
}

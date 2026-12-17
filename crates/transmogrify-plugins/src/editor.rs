//! A plain X11 window for a plugin to draw its own interface in. (Plugin
//! interfaces on Linux are X11, also under Wayland, where XWayland shows
//! them.)

use anyhow::{Context as _, Result};
use x11rb::connection::Connection;
use x11rb::protocol::xproto::{
    AtomEnum, ConfigureWindowAux, ConnectionExt as _, CreateWindowAux, EventMask, PropMode,
    WindowClass,
};
use x11rb::protocol::Event;
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;
use x11rb::COPY_DEPTH_FROM_PARENT;

pub struct Window {
    connection: RustConnection,
    id: u32,
    delete: u32,
}

impl Window {
    pub fn open(title: &str) -> Result<Self> {
        let (connection, screen) =
            x11rb::connect(None).context("plugin windows need X11 or XWayland")?;
        let root = &connection.setup().roots[screen];
        let id = connection.generate_id()?;
        connection.create_window(
            COPY_DEPTH_FROM_PARENT,
            id,
            root.root,
            0,
            0,
            640,
            480,
            0,
            WindowClass::INPUT_OUTPUT,
            root.root_visual,
            &CreateWindowAux::new()
                .background_pixel(root.black_pixel)
                .event_mask(EventMask::STRUCTURE_NOTIFY | EventMask::SUBSTRUCTURE_NOTIFY),
        )?;
        let atom =
            |name: &[u8]| -> Result<u32> { Ok(connection.intern_atom(false, name)?.reply()?.atom) };
        let protocols = atom(b"WM_PROTOCOLS")?;
        let delete = atom(b"WM_DELETE_WINDOW")?;
        let utf8 = atom(b"UTF8_STRING")?;
        let name = atom(b"_NET_WM_NAME")?;
        connection.change_property32(
            PropMode::REPLACE,
            id,
            protocols,
            AtomEnum::ATOM,
            &[delete],
        )?;
        connection.change_property8(PropMode::REPLACE, id, name, utf8, title.as_bytes())?;
        connection.change_property8(
            PropMode::REPLACE,
            id,
            AtomEnum::WM_NAME,
            AtomEnum::STRING,
            title.as_bytes(),
        )?;
        connection.change_property8(
            PropMode::REPLACE,
            id,
            AtomEnum::WM_CLASS,
            AtomEnum::STRING,
            b"transmogrify\0io.github.nykouu.Transmogrify\0",
        )?;
        connection.flush()?;
        Ok(Self {
            connection,
            id,
            delete,
        })
    }

    pub fn id(&self) -> u32 {
        self.id
    }

    pub fn show(&self) -> Result<()> {
        self.connection.map_window(self.id)?;
        self.connection.flush()?;
        Ok(())
    }

    pub fn resize(&self, width: u32, height: u32) -> Result<()> {
        let size = ConfigureWindowAux::new()
            .width(width.clamp(1, 16_000))
            .height(height.clamp(1, 16_000));
        self.connection.configure_window(self.id, &size)?;
        self.connection.flush()?;
        Ok(())
    }

    /// Handles window events; returns true if the user closed the window.
    pub fn closed(&self) -> bool {
        let mut closed = false;
        while let Ok(Some(event)) = self.connection.poll_for_event() {
            if let Event::ClientMessage(message) = event {
                closed |= message.data.as_data32()[0] == self.delete;
            }
        }
        closed
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        let _ = self.connection.destroy_window(self.id);
        let _ = self.connection.flush();
    }
}

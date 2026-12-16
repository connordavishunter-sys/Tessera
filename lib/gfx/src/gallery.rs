//! The scene the `widgets` program shows, a guest book, drawn the same way
//! by `gfxref` on the host (which feeds it the same input), so a test can
//! compare kiln's screen with it pixel for pixel: a heading, a name field
//! and a message field with their labels, Clear and Sign buttons, and a
//! line that says what happened. Sign (or Enter in the message field)
//! with a name counts a signature and empties the fields; without one it
//! asks for one. Enter in the name field moves on to the message.

use alloc::format;
use alloc::string::String;

use crate::widget::{Action, Align, Input, Style, Ui, Widget};
use crate::{Font, Rect, Theme};

pub const TITLE: &str = "Guest book";
/// The content's width; its height is what the rows need (`size`).
pub const W: i32 = 440;
pub const EMPTY: &str = "No one has signed yet.";

pub struct Gallery {
    pub ui: Ui,
    pub name: usize,
    pub message: usize,
    pub clear: usize,
    pub sign: usize,
    pub status: usize,
    pub signatures: u32,
}

/// What a `Gallery` did that its program may want to say.
pub enum Done {
    Signed(String),
    Cleared,
    NoName,
}

impl Default for Gallery {
    fn default() -> Self {
        Self::new()
    }
}

impl Gallery {
    pub fn new() -> Gallery {
        let mut ui = Ui::new();
        ui.row(Align::Fill, 0, [Widget::label(TITLE, Style::Heading)]);
        ui.row(Align::Fill, 0, [Widget::label("Name", Style::Body)]);
        let name = ui.row(Align::Fill, -6, [Widget::field("Your name")])[0];
        ui.row(Align::Fill, 0, [Widget::label("Message", Style::Body)]);
        let message = ui.row(Align::Fill, -6, [Widget::field("Say hello")])[0];
        let b = ui.row(Align::End, 4, [Widget::button("Clear", false), Widget::button("Sign", true)]);
        let status = ui.row(Align::Fill, 0, [Widget::label(EMPTY, Style::Muted)])[0];
        ui.set_focus(Some(name));
        Gallery { ui, name, message, clear: b[0], sign: b[1], status, signatures: 0 }
    }

    /// The content's size: `W` wide, as tall as the rows need.
    pub fn size(&self, ui: &Font, t: &Theme) -> (i32, i32) {
        (W, self.ui.min_size(ui, t).1)
    }

    /// Lay it out in `area` (the window's content, in the canvas).
    pub fn layout(&mut self, area: Rect, ui: &Font, t: &Theme) {
        self.ui.layout(area, ui, t);
    }

    /// Take an input; what came of it.
    pub fn input(&mut self, e: Input, ui: &Font, t: &Theme) -> Option<Done> {
        match self.ui.input(e, ui, t)? {
            Action::Clicked(i) if i == self.sign => self.sign(),
            Action::Submitted(i) if i == self.message => self.sign(),
            Action::Submitted(i) if i == self.name => {
                self.ui.set_focus(Some(self.message));
                None
            }
            Action::Clicked(i) if i == self.clear => {
                self.ui.set_text(self.name, "");
                self.ui.set_text(self.message, "");
                self.ui.set_text(self.status, "Cleared.");
                self.ui.set_focus(Some(self.name));
                Some(Done::Cleared)
            }
            _ => None,
        }
    }

    fn sign(&mut self) -> Option<Done> {
        let name = String::from(self.ui.text(self.name).trim());
        if name.is_empty() {
            self.ui.set_text(self.status, "A name, please.");
            self.ui.set_focus(Some(self.name));
            return Some(Done::NoName);
        }
        self.signatures += 1;
        let msg = self.ui.text(self.message).trim();
        let line = match (msg.is_empty(), self.signatures) {
            (true, 1) => format!("Signed by {}. 1 signature.", name),
            (true, n) => format!("Signed by {}. {} signatures.", name, n),
            (false, 1) => format!("{}: {} (1 signature)", name, msg),
            (false, n) => format!("{}: {} ({} signatures)", name, msg, n),
        };
        self.ui.set_text(self.status, &line);
        self.ui.set_text(self.name, "");
        self.ui.set_text(self.message, "");
        self.ui.set_focus(Some(self.name));
        Some(Done::Signed(name))
    }
}

//! The lock screen a panel lit after being off comes up on: a lock in the
//! middle and, under it, a track to slide its knob along, drawn as the
//! swipe-to-confirm control is. It asks for no password: it keeps a
//! finger that reaches for the phone from pressing the page underneath.

use crate::canvas::Canvas;
use crate::color::Rgba;
use crate::font::Fonts;
use crate::geom::Rect;
use crate::icons::{self, Icon};
use crate::lang::Lang;
use crate::texts;
use crate::theme::{Metrics, Theme};
use crate::widgets;

/// How far the foot of the track stands from the foot of the screen, how
/// wide the lock's disc is, how large the lock drawn on it is, and how far
/// under the disc what it says stands: all in dp.
const TRACK_FOOT_DP: f32 = 104.0;
const DISC_DP: f32 = 104.0;
const LOCK_DP: f32 = 50.0;
const HINT_DP: f32 = 34.0;

/// The track the knob is slid along, as the swipe-to-confirm control's.
pub fn track(m: &Metrics) -> Rect {
    let h = m.dp(56.0);
    Rect::new(m.margin, m.h as f32 - m.dp(TRACK_FOOT_DP) - h, m.w as f32 - m.margin * 2.0, h)
}

/// Draw the lock screen over the whole of `out`: the page's own colour, a
/// lock in the middle, what it says under it, and the track with its knob
/// `slide` of the way along.
pub fn draw(out: &mut Canvas, t: &Theme, f: &Fonts, l: Lang, slide: f32) {
    let m = &t.m;
    out.fill_rect(0.0, 0.0, out.w as f32, out.h as f32, t.pal.bg);
    let cx = m.w as f32 / 2.0;
    let track = self::track(m);
    // The lock stands a little above the middle of what is left above the
    // track, where a thumb reaches past it.
    let cy = track.y * 0.46;
    out.fill_circle(cx, cy, m.dp(DISC_DP) / 2.0, t.pal.badge);
    icons::glyph(out, Icon::Lock, cx, cy, m.dp(LOCK_DP), Rgba::rgb(255, 255, 255));
    out.text_center(&f.heading, l.pick(texts::lock::HINT), cx, cy + m.dp(DISC_DP) / 2.0 + m.dp(HINT_DP), m.row_title_px, t.pal.subtitle);
    widgets::confirm(out, t, f, track.y, l.pick(texts::lock::SLIDE), false, slide);
}

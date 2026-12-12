//! The speed graph, as in the Windows copy dialog: a grid, the part already
//! done tinted, the speed filled in along it and a line at the median speed.

use std::cell::RefCell;

use objc2::rc::Retained;
use objc2::{DefinedClass, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{NSBezierPath, NSColor, NSView};
use objc2_foundation::{MainThreadMarker, NSPoint, NSRect, NSSize};

/// Columns of the graph: it runs along the progress of the operation, not along time.
pub const COLUMNS: usize = 112;

#[derive(Default)]
pub struct Data {
    pub speeds: Vec<f64>,
    pub fraction: f64,
}

define_class!(
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "FerryGraph"]
    #[ivars = RefCell<Data>]
    pub struct Graph;

    impl Graph {
        #[unsafe(method(isFlipped))]
        fn flipped(&self) -> bool {
            true
        }

        #[unsafe(method(drawRect:))]
        fn draw(&self, _: NSRect) {
            let b = self.bounds();
            let (w, h) = (b.size.width, b.size.height);
            let data = self.ivars().borrow();
            let rect = |x: f64, y: f64, rw: f64, rh: f64| NSRect::new(NSPoint::new(x, y), NSSize::new(rw, rh));

            NSColor::controlBackgroundColor().setFill();
            NSBezierPath::fillRect(b);
            let accent = NSColor::controlAccentColor();
            accent.colorWithAlphaComponent(0.25).setFill();
            NSBezierPath::fillRect(rect(0.0, 0.0, data.fraction * w, h));

            // Twice the top speed, so that a steady copy sits half way up.
            let max = data.speeds.iter().copied().fold(1.0_f64, f64::max) * 2.0;
            let column = w / COLUMNS as f64;
            accent.setFill();
            for (i, v) in data.speeds.iter().enumerate() {
                let top = h - v / max * h;
                NSBezierPath::fillRect(rect(i as f64 * column, top, column + 0.5, h - top));
            }

            NSColor::labelColor().colorWithAlphaComponent(0.12).setStroke();
            for i in 1..4 {
                let y = (h * f64::from(i) / 4.0).round() + 0.5;
                NSBezierPath::strokeLineFromPoint_toPoint(NSPoint::new(0.0, y), NSPoint::new(w, y));
            }
            for i in 1..10 {
                let x = (w * f64::from(i) / 10.0).round() + 0.5;
                NSBezierPath::strokeLineFromPoint_toPoint(NSPoint::new(x, 0.0), NSPoint::new(x, h));
            }

            // The median speed so far, which a pause between two files does not
            // drag to the bottom. Before the first report it sits half way up.
            let mut seen = data.speeds.clone();
            seen.sort_by(f64::total_cmp);
            let y = h - seen.get(seen.len() / 2).copied().unwrap_or(max / 2.0) / max * h;
            let line = NSBezierPath::bezierPath();
            line.moveToPoint(NSPoint::new(0.0, y));
            line.lineToPoint(NSPoint::new(w, y));
            line.setLineWidth(1.5);
            NSColor::labelColor().colorWithAlphaComponent(0.9).setStroke();
            line.stroke();

            NSColor::separatorColor().setStroke();
            NSBezierPath::strokeRect(rect(0.5, 0.5, w - 1.0, h - 1.0));
        }
    }
);

impl Graph {
    pub fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(RefCell::new(Data::default()));
        unsafe { msg_send![super(this), init] }
    }

    pub fn set(&self, speeds: &[f64], fraction: f64) {
        {
            let mut d = self.ivars().borrow_mut();
            d.speeds.clear();
            d.speeds.extend_from_slice(speeds);
            d.fraction = fraction;
        }
        self.setNeedsDisplay(true);
    }
}

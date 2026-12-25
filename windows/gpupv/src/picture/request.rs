//! What a copy that the guest's kernel asks for is, and whether it can be one.
//!
//! The same message comes for four things:
//!
//! - The screen's picture, from a primary to a surface in the guest's own pages. The kernel's own queue sends it,
//!   with no data of the graphics driver's. The kernel copies it on to the display's memory with the processor.
//! - The screen's picture for a program that duplicates the screen. The same, but the target is on the card: a
//!   surface that the program's Direct3D made to be shared.
//! - The screen's picture for the kernel again, but with a target on the card, as its display driver asks for with a
//!   card there. The kernel made the target too, with no Direct3D, and its processor reads it.
//! - A window's picture, from a program that presents by a copy, as most OpenGL and Vulkan drivers do and
//!   Direct3D in its older way. The target is a staging surface of the kernel's, which its processor reads next
//!   to draw the window. If it fails the program hears that nobody can see its window.
//!
//! All the numbers are the guest's, and nothing ties them to each other.

use guesthouse_messages::Status;
use guesthouse_messages::queue::CopyToStaging;

use super::bounds::{Size, is_inside_both};
use super::describe::{InRows, LONGEST_SIDE, described, in_rows, rows_of_record};
use super::log::Log;
use super::pages::Target;
use super::{Backing, Gpu, Held, Part};

/// Of a screen's or a window's pixel. Some have more.
const LEAST_PIXEL_BYTES: u64 = 4;

/// A copy that can be one, as far as that is known before the card is through with the picture.
pub enum Request {
    /// The screen's, to the guest's pages or to a surface of the kernel's on the card.
    Screen(Desktop),
    /// For the card to make.
    Copy(Copy),
}

/// Where the processor writes the screen's picture.
pub enum Onto {
    /// The guest's own pages.
    Pages(Target),
    /// A surface that the processor reaches in one piece, on the card or not.
    Rows(InRows),
}

/// The screen's picture, which the card copies to memory of the PC's and the processor from there to its target.
pub struct Desktop {
    pub part: Part,
    /// How large the whole surface is that it's on.
    pub whole: Size,
    pub target: Onto,
}

/// A copy for the card to make.
pub struct Copy {
    pub part: Part,
    /// For the log: which of the two it is, and that with its numbers.
    pub what: &'static str,
    pub about: String,
}

/// Whether it has less memory than such a picture takes. Nobody may have said how much it has.
fn is_too_small(held: &Held, (width, height): Size) -> bool {
    held.bytes != 0 && held.bytes < u64::from(width) * u64::from(height) * LEAST_PIXEL_BYTES
}

/// Reads what is asked for. What makes no sense or can't be done is refused, and the second is noted.
pub fn read(gpu: &dyn Gpu, log: &Log, copy: &CopyToStaging) -> Result<Request, Status> {
    // Another program's surface isn't found either.
    let (Some(source), Some(target)) = (gpu.hold(copy.source), gpu.hold(copy.target)) else {
        return Err(Status::INVALID_PARAMETER);
    };
    let size_of = |held: &Held| {
        let surface = described(gpu.vendor(), &held.private_data)?;
        Some((surface.width, surface.height))
    };
    let (Some(size), Some(target_size)) = (size_of(&source), size_of(&target)) else {
        log.note("a picture is on something that isn't described as a surface".into());
        return Err(Status::INVALID_PARAMETER);
    };
    let (from, to) = (copy.source_rectangle, (copy.target_left, copy.target_top));
    if size.0 > LONGEST_SIDE || size.1 > LONGEST_SIDE || !is_inside_both(&from, to, size, target_size) {
        return Err(Status::INVALID_PARAMETER);
    }
    // Whatever the picture is of, a copy is work for the card.
    if !gpu.may_work() {
        log.note("a picture isn't copied, as the guest's work is only written down".into());
        return Err(Status::NOT_SUPPORTED);
    }
    let on_card = |held: &Held| matches!(held.backing, Backing::Host { .. });
    // A program's driver may have nothing to say either, and only a screen's surface is a primary.
    let of_screen = source.primary && copy.private_size == 0;
    if of_screen && on_card(&source) && !on_card(&target) {
        let refused = |status, why: String| {
            let text = format!("the screen's picture isn't copied to the guest's pages: {why}");
            log.note_of("the screen's picture not to the guest's pages".into(), &text);
            Err(status)
        };
        if is_too_small(&source, size) {
            let ((width, height), bytes) = (size, source.bytes);
            let why = format!("its {width}x{height} don't fit in {bytes:#x} bytes");
            return refused(Status::INVALID_PARAMETER, why);
        }
        let onto = match target.backing {
            Backing::Plain { .. } => rows_of_record(&target.private_data)
                .filter(|rows| rows.size == target_size)
                .map(Onto::Rows)
                .ok_or_else(|| "its rows make no sense".into()),
            _ => Target::new(gpu, &target, target_size).map(Onto::Pages),
        };
        let onto = match onto {
            Ok(onto) => onto,
            Err(why) => return refused(Status::INVALID_PARAMETER, why),
        };
        let part = Part { queue: copy.context, source, target, from, to };
        return Ok(Request::Screen(Desktop { part, whole: size, target: onto }));
    }

    let what = if of_screen { "the screen's picture for a program" } else { "a window's picture" };
    let side = |held: &Held, (width, height): Size| {
        let of_direct3d = held.runtime_data.len();
        format!("{width}x{height} in {:#x} bytes, {of_direct3d} of Direct3D's data", held.bytes)
    };
    let about = format!("{what} ({}, to {})", side(&source, size), side(&target, target_size));
    if !on_card(&source) || !on_card(&target) {
        let text =
            format!("{about}: isn't copied, as the card doesn't reach the guest's own pages from here");
        log.note_of(format!("{what} in the guest's pages"), &text);
        return Err(Status::NOT_SUPPORTED);
    }
    // The card would read and write the same place at once.
    if source.backing == target.backing {
        return Err(Status::INVALID_PARAMETER);
    }
    for (held, (width, height)) in [(&source, size), (&target, target_size)] {
        if is_too_small(held, (width, height)) {
            let text =
                format!("{about}: isn't copied, as {width}x{height} don't fit in {:#x} bytes", held.bytes);
            log.note_of(format!("{what} too large"), &text);
            return Err(Status::INVALID_PARAMETER);
        }
    }
    let rows = in_rows(gpu.vendor(), &target.private_data).filter(|rows| rows.size == target_size);
    let is_kernels = of_screen && target.runtime_data.is_empty();
    let part = Part { queue: copy.context, source, target, from, to };
    if let Some(rows) = rows.filter(|_| is_kernels) {
        return Ok(Request::Screen(Desktop { part, whole: size, target: Onto::Rows(rows) }));
    }
    Ok(Request::Copy(Copy { part, what, about }))
}

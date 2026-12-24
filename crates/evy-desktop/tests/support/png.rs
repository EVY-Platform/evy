//! The picture of an offscreen window, checked and written as a PNG.

use std::collections::HashSet;
use std::path::Path;

use anyhow::{Context as _, Result, bail, ensure};
use gpui::{AnyWindowHandle, HeadlessAppContext};
use gpui_kit::test::TestWindowExt as _;

/// Writes what `window` shows to `path`, and fails for a picture nothing was drawn in: one with fewer
/// distinct colours than `min_colours`, or of another size than the window.
pub(crate) fn save(
    cx: &mut HeadlessAppContext,
    window: AnyWindowHandle,
    path: &Path,
    min_colours: usize,
) -> Result<(u32, u32)> {
    cx.run_until_parked();
    // Two frames: the message list measures rows on the first and settles at the tail on the next.
    for _ in 0..2 {
        cx.update_window(window, |_, window, cx| window.render_frame(cx))?;
        cx.run_until_parked();
    }
    let image = cx
        .capture_screenshot(window)
        .context("offscreen renderer")?;
    image
        .save(path)
        .with_context(|| format!("writing {}", path.display()))?;
    // Checked after it is written, so a picture that fails can be looked at.
    let expected = cx.update_window(window, |_, window, _| {
        window
            .viewport_size()
            .to_device_pixels(window.scale_factor())
    })?;
    let expected = (
        u32::try_from(expected.width.0)?,
        u32::try_from(expected.height.0)?,
    );
    check_drawn(
        image.dimensions(),
        image.pixels().map(|p| p.0),
        expected,
        min_colours,
    )?;
    Ok(image.dimensions())
}

/// Fails for an image of another size than the window, or one with too few colours to hold text:
/// blank, or panels without their content.
fn check_drawn(
    dimensions: (u32, u32),
    pixels: impl Iterator<Item = [u8; 4]>,
    expected: (u32, u32),
    min_colours: usize,
) -> Result<()> {
    ensure!(
        dimensions == expected,
        "the picture is {dimensions:?} pixels, the window {expected:?}"
    );
    // Stops at enough colours: hashing every pixel is slow in a debug build.
    let mut colours = HashSet::new();
    for pixel in pixels {
        colours.insert(pixel);
        if colours.len() >= min_colours {
            return Ok(());
        }
    }
    bail!(
        "the picture has {} colours, fewer than {}: nothing was drawn",
        colours.len(),
        min_colours
    )
}

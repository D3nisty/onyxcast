//! `cargo xtask icon`: renders `crates/onyxcast/assets/onyxcast.svg` into
//! the Windows icon (`onyxcast.ico`, every size Explorer and the taskbar
//! ask for) and a 256 px PNG. Both are committed; run it after changing
//! the SVG.

use std::fs::File;
use std::io::BufWriter;
use std::path::Path;

use anyhow::{Context, Result, anyhow};
use resvg::tiny_skia::{Pixmap, Transform};
use resvg::usvg;

use crate::workspace_root;

/// The sizes in the .ico: small icons, the taskbar at every scale, and
/// Explorer's large views.
const SIZES: [u32; 9] = [16, 20, 24, 32, 40, 48, 64, 128, 256];

pub fn run() -> Result<()> {
    let assets = workspace_root()
        .join("crates")
        .join("onyxcast")
        .join("assets");
    let svg = assets.join("onyxcast.svg");
    let data = std::fs::read(&svg).with_context(|| format!("reading {}", svg.display()))?;
    let tree = usvg::Tree::from_data(
        &data,
        &usvg::Options::default(),
        &usvg::Resolvers::default(),
    )
    .with_context(|| format!("parsing {}", svg.display()))?;

    let mut icon = ico::IconDir::new(ico::ResourceType::Icon);
    for size in SIZES {
        let rgba = render(&tree, size)?;
        let image = ico::IconImage::from_rgba_data(size, size, rgba);
        icon.add_entry(ico::IconDirEntry::encode(&image)?);
    }
    let ico_path = assets.join("onyxcast.ico");
    icon.write(BufWriter::new(File::create(&ico_path)?))?;

    let png_path = assets.join("onyxcast.png");
    let pixmap = pixmap(&tree, 256)?;
    pixmap
        .save_png(&png_path)
        .map_err(|e| anyhow!("writing {}: {e}", png_path.display()))?;
    println!("wrote {} and {}", ico_path.display(), png_path.display());
    Ok(())
}

/// The icon as a PNG of `size` pixels for the Mac, whose icons keep more
/// room around them: 824 of 1024 pixels, where the SVG fills 928.
pub fn mac_png(size: u32, path: &Path) -> Result<()> {
    let svg = workspace_root().join("crates/onyxcast/assets/onyxcast.svg");
    let data = std::fs::read(&svg).with_context(|| format!("reading {}", svg.display()))?;
    let tree = usvg::Tree::from_data(
        &data,
        &usvg::Options::default(),
        &usvg::Resolvers::default(),
    )?;
    let mut pixmap = Pixmap::new(size, size).ok_or_else(|| anyhow!("bad size {size}"))?;
    let (whole, share) = (size as f32, 824.0 / 928.0);
    let scale = whole * share / tree.size().width();
    let margin = whole * (1.0 - share) / 2.0;
    resvg::render(
        &tree,
        Transform::from_scale(scale, scale).post_translate(margin, margin),
        &mut pixmap.as_mut(),
    );
    pixmap
        .save_png(path)
        .map_err(|e| anyhow!("writing {}: {e}", path.display()))
}

fn pixmap(tree: &usvg::Tree, size: u32) -> Result<Pixmap> {
    let mut pixmap = Pixmap::new(size, size).ok_or_else(|| anyhow!("bad size {size}"))?;
    let scale = size as f32 / tree.size().width();
    resvg::render(
        tree,
        Transform::from_scale(scale, scale),
        &mut pixmap.as_mut(),
    );
    Ok(pixmap)
}

/// Straight-alpha RGBA, as .ico files hold it.
fn render(tree: &usvg::Tree, size: u32) -> Result<Vec<u8>> {
    let pixmap = pixmap(tree, size)?;
    Ok(pixmap
        .pixels()
        .iter()
        .flat_map(|p| {
            let c = p.demultiply();
            [c.red(), c.green(), c.blue(), c.alpha()]
        })
        .collect())
}

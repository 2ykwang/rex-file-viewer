use std::io::{BufReader, Read};
use std::path::Path;
use std::sync::LazyLock;

use anyhow::{Context, Result, ensure};
use image::imageops::FilterType;
use image::{DynamicImage, ImageDecoder, ImageReader, Rgba, RgbaImage};
use ratatui::layout::Size;
use ratatui_image::picker::Picker;
use ratatui_image::protocol::Protocol;
use ratatui_image::{FontSize, Resize};
use resvg::tiny_skia::{Pixmap, Transform};
use resvg::usvg::{self, FontdbResolver, ImageHrefResolver};

use super::open;

/// A small drawing isn't enlarged more than this.
const MOST_SCALE: f32 = 4.0;
/// What a photo may take in memory. A file of a few bytes can claim to be a huge one.
const MOST_PHOTO_BYTES: u64 = 256 * 1024 * 1024;
const MOST_DRAWING_BYTES: u64 = 16 * 1024 * 1024;

/// Read when a drawing with text first needs them.
static FONTS: LazyLock<FontdbResolver> = LazyLock::new(FontdbResolver::system);

/// A picture made to fit, and its size in pixels.
pub fn draw(picker: &Picker, path: &Path, size: Size) -> Result<(Protocol, (u32, u32))> {
    let (image, pixels) = if has_extension(path, &["svg"]) {
        drawing(path, picker.font_size(), size)?
    } else {
        let image = photo(path)?;
        let pixels = (image.width(), image.height());
        (image, pixels)
    };
    let fit = Resize::Fit(Some(FilterType::Triangle));
    Ok((picker.new_protocol(on_a_page(image), size, fit)?, pixels))
}

pub fn has_extension(path: &Path, names: &[&str]) -> bool {
    let extension = path.extension().and_then(|name| name.to_str());
    extension.is_some_and(|extension| {
        names
            .iter()
            .any(|name| name.eq_ignore_ascii_case(extension))
    })
}

fn photo(path: &Path) -> Result<DynamicImage> {
    let (file, length) = open(path)?;
    ensure!(length <= MOST_PHOTO_BYTES, "it's too large");
    let mut decoder = ImageReader::new(BufReader::new(file))
        .with_guessed_format()?
        .into_decoder()?;
    ensure!(decoder.total_bytes() <= MOST_PHOTO_BYTES, "it's too large");
    // Cameras say which way is up instead of turning the picture.
    let orientation = decoder.orientation()?;
    let mut image = DynamicImage::from_decoder(decoder)?;
    image.apply_orientation(orientation);
    Ok(image)
}

fn drawing(path: &Path, font: FontSize, size: Size) -> Result<(DynamicImage, (u32, u32))> {
    let (mut file, length) = open(path)?;
    ensure!(length <= MOST_DRAWING_BYTES, "it's too large");
    let mut source = Vec::new();
    file.read_to_end(&mut source)?;
    let options = usvg::Options {
        resources_dir: path.parent().map(Path::to_owned),
        ..usvg::Options::default()
    };
    let load = ImageHrefResolver::default_string_resolver();
    let resolvers = usvg::Resolvers {
        font: &*FONTS,
        image_href: ImageHrefResolver {
            resolve_string: Box::new(move |link, options, resolvers| {
                let file = open(&options.get_abs_path(Path::new(link)));
                let is_fine = file.is_ok_and(|(_, length)| length <= MOST_DRAWING_BYTES);
                is_fine.then(|| load(link, options, resolvers)).flatten()
            }),
            ..ImageHrefResolver::default()
        },
    };
    let tree = usvg::Tree::from_data(&source, &options, &resolvers)?;
    let (width, height) = (tree.size().width(), tree.size().height());
    let most = |cells: u16, pixels: u16| f32::from(cells) * f32::from(pixels);
    let scale = (most(size.width, font.width) / width)
        .min(most(size.height, font.height) / height)
        .min(MOST_SCALE);
    let pixels = |length: f32| (length * scale).round().max(1.0) as u32;
    let mut canvas = Pixmap::new(pixels(width), pixels(height)).context("it's too large")?;
    let transform = Transform::from_scale(scale, scale);
    resvg::render(&tree, transform, &mut canvas.as_mut());
    let (columns, rows) = (canvas.width(), canvas.height());
    let image = RgbaImage::from_raw(columns, rows, canvas.take_demultiplied());
    let image = image.context("it's too large")?;
    Ok((image.into(), (width.round() as u32, height.round() as u32)))
}

/// Puts a picture with see-through parts on white, or on black when it's a bright one. Most are
/// made for a white page, and would be hard to see in a dark window.
fn on_a_page(image: DynamicImage) -> DynamicImage {
    if !image.color().has_alpha() {
        return image;
    }
    let mut image = image.into_rgba8();
    let (mut light, mut weight) = (0_u64, 0_u64);
    for Rgba([red, green, blue, alpha]) in image.pixels() {
        let brightness = u64::from(*red) * 3 + u64::from(*green) * 6 + u64::from(*blue);
        light += brightness * u64::from(*alpha) / 10;
        weight += u64::from(*alpha);
    }
    let page = if light > weight * 200 { 0x20 } else { 0xff };
    for Rgba([red, green, blue, alpha]) in image.pixels_mut() {
        let share = u32::from(*alpha);
        for channel in [red, green, blue] {
            *channel = ((u32::from(*channel) * share + page * (255 - share)) / 255) as u8;
        }
        *alpha = 255;
    }
    DynamicImage::ImageRgba8(image).into_rgb8().into()
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    fn pixel(color: [u8; 4]) -> [u8; 3] {
        // Half of it is see-through.
        let image = RgbaImage::from_fn(2, 1, |x, _| Rgba(if x == 0 { color } else { [0; 4] }));
        on_a_page(image.into()).into_rgb8().get_pixel(1, 0).0
    }

    #[test]
    fn a_see_through_picture_gets_a_page_it_can_be_seen_on() {
        assert_eq!(pixel([20, 20, 20, 255]), [255; 3]);
        assert_eq!(pixel([250, 250, 250, 255]), [0x20; 3]);
    }

    #[test]
    fn a_drawing_fills_the_room_it_gets() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("x.SVG");
        let source = r#"<svg xmlns="http://www.w3.org/2000/svg" width="200" height="100">
            <rect width="200" height="100" fill="red"/><text y="50">글자</text></svg>"#;
        fs::write(&path, source).unwrap();
        let font = FontSize::new(10, 20);
        let (image, size) = drawing(&path, font, Size::new(40, 40)).unwrap();
        assert_eq!((image.width(), image.height()), (400, 200));
        assert_eq!(size, (200, 100));
        assert!(draw(&Picker::halfblocks(), &path, Size::new(40, 40)).is_ok());
        fs::write(&path, "<svg").unwrap();
        assert!(draw(&Picker::halfblocks(), &path, Size::new(40, 40)).is_err());
    }

    #[test]
    fn a_picture_that_would_fill_the_memory_is_not_drawn() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("a.gif");
        // It has one pixel, and says that it's 16,000 by 10,000.
        let source = b"GIF89a\x80\x3e\x10\x27\x80\0\0\xff\xff\xff\0\0\0,\0\0\0\0\x01\0\x01\0\0\
            \x02\x02\x44\x01\0;";
        fs::write(&path, source).unwrap();
        let drawn = draw(&Picker::halfblocks(), &path, Size::new(40, 40));
        assert_eq!(drawn.err().unwrap().to_string(), "it's too large");
    }
}

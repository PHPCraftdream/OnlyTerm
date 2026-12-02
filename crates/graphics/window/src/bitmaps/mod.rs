use crate::color::{LinearRgba, SrgbaPixel};
use crate::{Point, Rect, Size};
use downcast_rs::{impl_downcast, Downcast};
use std::cell::RefCell;

pub mod atlas;

pub struct TextureUnit;
pub type TextureCoord = euclid::Point2D<f32, TextureUnit>;
pub type TextureRect = euclid::Rect<f32, TextureUnit>;
pub type TextureSize = euclid::Size2D<f32, TextureUnit>;

/// Represents a big endian bgra32 bitmap that may not be present
/// in local RAM, but may be addressable in eg: video RAM
pub trait Texture2d: Downcast {
    /// Copy the bits from the source bitmap to the texture at the location
    /// specified by the rectangle.
    /// The dimensions of the rectangle must match the source image
    fn write(&self, rect: Rect, im: &dyn BitmapImage);

    /// Copy the bits from the texture at the location specified by the rectangle
    /// into the bitmap image.
    /// The dimensions of the rectangle must match the source image
    fn read(&self, rect: Rect, im: &mut dyn BitmapImage);

    /// Returns the width of the texture in pixels
    fn width(&self) -> usize;

    /// Returns the height of the texture in pixels
    fn height(&self) -> usize;

    /// Converts a rect in pixel coordinates to texture coordinates
    fn to_texture_coords(&self, coords: Rect) -> TextureRect {
        let coords = coords.to_f32();
        let width = self.width() as f32;
        let height = self.height() as f32;
        TextureRect::new(
            TextureCoord::new(coords.min_x() / width, coords.min_y() / height),
            TextureSize::new(coords.size.width / width, coords.size.height / height),
        )
    }
}
impl_downcast!(Texture2d);

/// A bitmap in big endian rbga32 color format with abstract
/// storage filled in by the trait implementation.
///
/// An implementation provides its storage as a slice and its dimensions; they
/// are two separate pieces of information, and for an image that came from
/// outside (a mux server, a file) they can disagree. So every accessor here
/// checks the length of the storage against the dimensions, and the coordinates
/// against both, before it touches a pixel: a disagreement is a panic at the
/// accessor, never a read or write outside the storage.
pub trait BitmapImage {
    /// The bgra32 pixel storage: rows of `width` pixels of 4 bytes each, one
    /// after the other, `width * height * 4` bytes or more.
    fn pixel_bytes(&self) -> &[u8];

    /// The same storage, to write to.
    fn pixel_bytes_mut(&mut self) -> &mut [u8];

    /// Return the pair (width, height) of the image, measured in pixels
    fn image_dimensions(&self) -> (usize, usize);

    /// The number of bytes that the dimensions call for.
    fn byte_len(&self) -> usize {
        let (width, height) = self.image_dimensions();
        width
            .checked_mul(height)
            .and_then(|pixels| pixels.checked_mul(4))
            .unwrap_or_else(|| panic!("a {width}x{height} image does not fit in memory"))
    }

    fn pixel_data_slice(&self) -> &[u8] {
        let len = self.byte_len();
        let bytes = self.pixel_bytes();
        assert!(
            bytes.len() >= len,
            "the pixel storage has {} bytes, the image dimensions call for {len}",
            bytes.len()
        );
        &bytes[..len]
    }

    fn pixel_data_slice_mut(&mut self) -> &mut [u8] {
        let len = self.byte_len();
        let have = self.pixel_bytes().len();
        assert!(
            have >= len,
            "the pixel storage has {have} bytes, the image dimensions call for {len}"
        );
        &mut self.pixel_bytes_mut()[..len]
    }

    #[inline]
    fn pixels(&self) -> &[u32] {
        // SAFETY: every bit pattern is a valid `u32`, and `align_to` hands back
        // only the part of the slice that is aligned for `u32`; what is left over
        // at either end is checked to be nothing.
        let (head, pixels, tail) = unsafe { self.pixel_data_slice().align_to::<u32>() };
        assert!(
            head.is_empty() && tail.is_empty(),
            "the pixel storage is not aligned for 32 bit pixels"
        );
        pixels
    }

    #[inline]
    fn pixels_mut(&mut self) -> &mut [u32] {
        // SAFETY: as in `pixels`.
        let (head, pixels, tail) = unsafe { self.pixel_data_slice_mut().align_to_mut::<u32>() };
        assert!(
            head.is_empty() && tail.is_empty(),
            "the pixel storage is not aligned for 32 bit pixels"
        );
        pixels
    }

    #[inline]
    /// Obtain a mutable reference to the raw bgra pixel at the specified coordinates
    fn pixel_mut(&mut self, x: usize, y: usize) -> &mut u32 {
        let (width, height) = self.image_dimensions();
        assert!(
            x < width && y < height,
            "x={x} width={width} y={y} height={height}"
        );
        &mut self.pixels_mut()[y * width + x]
    }

    #[inline]
    /// Read the raw bgra pixel at the specified coordinates
    fn pixel(&self, x: usize, y: usize) -> &u32 {
        let (width, height) = self.image_dimensions();
        assert!(
            x < width && y < height,
            "x={x} width={width} y={y} height={height}"
        );
        &self.pixels()[y * width + x]
    }

    /// The pixels `x1..x2` of row `y`.
    #[inline]
    fn horizontal_pixel_range(&self, x1: usize, x2: usize, y: usize) -> &[u32] {
        let (width, height) = self.image_dimensions();
        assert!(
            x1 <= x2 && x2 <= width && y < height,
            "x1={x1} x2={x2} width={width} y={y} height={height}"
        );
        &self.pixels()[y * width + x1..y * width + x2]
    }

    #[inline]
    fn horizontal_pixel_range_mut(&mut self, x1: usize, x2: usize, y: usize) -> &mut [u32] {
        let (width, height) = self.image_dimensions();
        assert!(
            x1 <= x2 && x2 <= width && y < height,
            "x1={x1} x2={x2} width={width} y={y} height={height}"
        );
        &mut self.pixels_mut()[y * width + x1..y * width + x2]
    }

    /// Clear the entire image to the specific color
    fn clear(&mut self, color: SrgbaPixel) {
        for c in self.pixels_mut() {
            *c = color.as_srgba32();
        }
    }

    /// Fill the part of `rect` that is inside the image.
    fn clear_rect(&mut self, rect: Rect, color: SrgbaPixel) {
        let (dim_width, dim_height) = self.image_dimensions();
        let Some(inside) = rect.intersection(&Rect::from_size(Size::new(
            dim_width as isize,
            dim_height as isize,
        ))) else {
            return;
        };
        let (x1, x2) = (inside.min_x() as usize, inside.max_x() as usize);
        for y in inside.min_y() as usize..inside.max_y() as usize {
            self.horizontal_pixel_range_mut(x1, x2, y)
                .fill(color.as_srgba32());
        }
    }

    /// Draw a line starting at `start` and ending at `end`.
    /// The line will be anti-aliased and applied to the surface.
    fn draw_line(&mut self, start: Point, end: Point, color: SrgbaPixel) {
        let (dim_width, dim_height) = self.image_dimensions();
        let linear = color.to_linear();
        let (red, green, blue, alpha) = linear.tuple();

        for ((x, y), value) in line_drawing::XiaolinWu::<f32, isize>::new(
            (start.x as f32, start.y as f32),
            (end.x as f32, end.y as f32),
        ) {
            if y < 0 || x < 0 {
                continue;
            }
            if y >= dim_height as isize || x >= dim_width as isize {
                continue;
            }
            let pix = self.pixel_mut(x as usize, y as usize);

            let color = LinearRgba::with_components(red, green, blue, alpha * value);
            *pix = color.srgba_pixel().as_srgba32();
        }
    }

    /// Draw a 1-pixel wide rectangle
    fn draw_rect(&mut self, rect: Rect, color: SrgbaPixel) {
        let bottom_right = rect.origin.add_size(&rect.size);

        // Draw the vertical lines down either side
        self.draw_line(
            rect.origin,
            Point::new(rect.origin.x, bottom_right.y),
            color,
        );
        self.draw_line(
            Point::new(bottom_right.x, rect.origin.y),
            bottom_right,
            color,
        );
        // And the horizontals for the top and bottom
        self.draw_line(
            rect.origin,
            Point::new(bottom_right.x, rect.origin.y),
            color,
        );
        self.draw_line(
            Point::new(rect.origin.x, bottom_right.y),
            bottom_right,
            color,
        );
    }

    /// Copy `src_rect` of `im` (all of it by default) to this image with its
    /// top left corner at `dest_top_left`. Whatever of the source rectangle is
    /// not inside `im`, and whatever of the copy lands outside this image, is
    /// left out; the rest keeps its place.
    fn draw_image(&mut self, dest_top_left: Point, src_rect: Option<Rect>, im: &dyn BitmapImage) {
        let (im_width, im_height) = im.image_dimensions();
        let (dim_width, dim_height) = self.image_dimensions();
        let src_rect = src_rect
            .unwrap_or_else(|| Rect::from_size(Size::new(im_width as isize, im_height as isize)));

        // The part of the source that exists, and where it goes.
        let Some(src) = overlap(
            &src_rect,
            &Rect::from_size(Size::new(im_width as isize, im_height as isize)),
        ) else {
            return;
        };
        let dest = Rect::new(
            Point::new(
                dest_top_left
                    .x
                    .saturating_add(src.origin.x.saturating_sub(src_rect.origin.x)),
                dest_top_left
                    .y
                    .saturating_add(src.origin.y.saturating_sub(src_rect.origin.y)),
            ),
            src.size,
        );
        // The part of that which is inside this image.
        let Some(visible) = overlap(
            &dest,
            &Rect::from_size(Size::new(dim_width as isize, dim_height as isize)),
        ) else {
            return;
        };
        let src_x = (src.origin.x + (visible.origin.x - dest.origin.x)) as usize;
        let src_y = (src.origin.y + (visible.origin.y - dest.origin.y)) as usize;
        let width = visible.size.width as usize;

        for row in 0..visible.size.height as usize {
            let src_pixels = im.horizontal_pixel_range(src_x, src_x + width, src_y + row);
            let dest_x = visible.origin.x as usize;
            let dest_y = visible.origin.y as usize + row;
            self.horizontal_pixel_range_mut(dest_x, dest_x + width, dest_y)
                .copy_from_slice(src_pixels);
        }
    }
}

/// Where two rectangles cover the same pixels, if they do. Unlike
/// `Rect::intersection` it does not overflow for a rectangle that is far out,
/// which `draw_image` takes from its caller as it is.
fn overlap(a: &Rect, b: &Rect) -> Option<Rect> {
    let left = a.origin.x.max(b.origin.x);
    let top = a.origin.y.max(b.origin.y);
    let right = a
        .origin
        .x
        .saturating_add(a.size.width)
        .min(b.origin.x.saturating_add(b.size.width));
    let bottom = a
        .origin
        .y
        .saturating_add(a.size.height)
        .min(b.origin.y.saturating_add(b.size.height));
    if right <= left || bottom <= top {
        return None;
    }
    Some(Rect::new(
        Point::new(left, top),
        Size::new(right.saturating_sub(left), bottom.saturating_sub(top)),
    ))
}

/// A bitmap in big endian bgra32 color format, with storage
/// in a Vec<u8>.
#[derive(Clone)]
pub struct Image {
    data: Vec<u8>,
    width: usize,
    height: usize,
}

impl std::fmt::Debug for Image {
    fn fmt(&self, fmt: &mut std::fmt::Formatter) -> std::fmt::Result {
        fmt.debug_struct("Image")
            .field("width", &self.width)
            .field("height", &self.height)
            .finish()
    }
}

impl From<Image> for Vec<u8> {
    fn from(val: Image) -> Self {
        val.data
    }
}

impl Image {
    /// Create a new bgra32 image buffer with the specified dimensions.
    /// The buffer is initialized to all zeroes.
    pub fn new(width: usize, height: usize) -> Image {
        let size = width
            .checked_mul(height)
            .and_then(|pixels| pixels.checked_mul(4))
            .unwrap_or_else(|| panic!("a {width}x{height} image does not fit in memory"));
        Image {
            data: vec![0; size],
            width,
            height,
        }
    }

    /// Takes the bgra32 pixels of a `width` by `height` image.
    ///
    /// # Panics
    /// If `data` is not exactly `width * height * 4` bytes: a pixel buffer and
    /// the dimensions that it is read with must agree. See `try_from_raw` for
    /// data that comes from outside.
    pub fn from_raw(width: usize, height: usize, data: Vec<u8>) -> Self {
        match Self::try_from_raw(width, height, data) {
            Ok(image) => image,
            Err(err) => panic!("{err}"),
        }
    }

    /// Like `from_raw`, for data that can be wrong: an error says how.
    pub fn try_from_raw(
        width: usize,
        height: usize,
        data: Vec<u8>,
    ) -> Result<Self, ImageSizeError> {
        let expected = width
            .checked_mul(height)
            .and_then(|pixels| pixels.checked_mul(4))
            .ok_or(ImageSizeError {
                width,
                height,
                len: data.len(),
                expected: None,
            })?;
        if data.len() != expected {
            return Err(ImageSizeError {
                width,
                height,
                len: data.len(),
                expected: Some(expected),
            });
        }
        Ok(Self {
            data,
            width,
            height,
        })
    }

    /// Create a new bgra32 image buffer with the specified dimensions.
    /// The buffer is populated with the source data in rgba32 format.
    pub fn with_rgba32(width: usize, height: usize, stride: usize, data: &[u8]) -> Image {
        let mut image = Image::new(width, height);
        for y in 0..height {
            let src_offset = y * stride;
            let dest_offset = y * width * 4;
            #[allow(clippy::identity_op)]
            for x in 0..width {
                let red = data[src_offset + (x * 4) + 0];
                let green = data[src_offset + (x * 4) + 1];
                let blue = data[src_offset + (x * 4) + 2];
                let alpha = data[src_offset + (x * 4) + 3];
                image.data[dest_offset + (x * 4) + 0] = red;
                image.data[dest_offset + (x * 4) + 1] = green;
                image.data[dest_offset + (x * 4) + 2] = blue;
                image.data[dest_offset + (x * 4) + 3] = alpha;
            }
        }
        image
    }

    /// Creates a new image with the contents of the current image, but
    /// resized to the specified dimensions.
    pub fn resize(&self, width: usize, height: usize) -> Image {
        let mut dest = Image::new(width, height);
        let algo = if (width * height) < (self.width * self.height) {
            resize::Type::Lanczos3
        } else {
            resize::Type::Mitchell
        };
        resize::new(
            self.width,
            self.height,
            width,
            height,
            resize::Pixel::RGBA,
            algo,
        )
        .resize(&self.data, &mut dest.data);
        dest
    }

    pub fn scale_by(&self, scale: f64) -> Image {
        let width = (self.width as f64 * scale) as usize;
        let height = (self.height as f64 * scale) as usize;
        self.resize(width, height)
    }

    #[allow(dead_code)]
    pub fn log_bits(&self) {
        log::info!("Image pixels:");
        for y in 0..self.height {
            let row = self.horizontal_pixel_range(0, self.width, y);
            let mut line = String::new();
            for p in row {
                line.push_str(&format!("{:08x} ", *p));
            }
            log::info!("{}", line);
        }
    }
}

impl BitmapImage for Image {
    fn pixel_bytes(&self) -> &[u8] {
        &self.data
    }

    fn pixel_bytes_mut(&mut self) -> &mut [u8] {
        &mut self.data
    }

    fn image_dimensions(&self) -> (usize, usize) {
        (self.width, self.height)
    }
}

/// The pixel buffer of an image is not the size that its dimensions call for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageSizeError {
    pub width: usize,
    pub height: usize,
    pub len: usize,
    /// `None` when `width * height * 4` itself does not fit in a `usize`.
    pub expected: Option<usize>,
}

impl std::fmt::Display for ImageSizeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.expected {
            Some(expected) => write!(
                f,
                "a {}x{} image takes {expected} bytes of pixels, but {} were given",
                self.width, self.height, self.len
            ),
            None => write!(
                f,
                "a {}x{} image is too large to be described in bytes",
                self.width, self.height
            ),
        }
    }
}

impl std::error::Error for ImageSizeError {}

#[derive(Debug)]
pub struct ImageTexture {
    pub image: RefCell<Image>,
}

impl ImageTexture {
    pub fn new(width: usize, height: usize) -> Self {
        let im = Image::new(width, height);
        Self {
            image: RefCell::new(im),
        }
    }
}

impl Texture2d for ImageTexture {
    fn write(&self, rect: Rect, im: &dyn BitmapImage) {
        let mut image = self.image.borrow_mut();
        image.draw_image(rect.origin, None, im);
    }

    fn read(&self, _rect: Rect, _im: &mut dyn BitmapImage) {
        unimplemented!();
    }

    /// Returns the width of the texture in pixels
    fn width(&self) -> usize {
        let (width, _height) = self.image.borrow().image_dimensions();
        width
    }

    /// Returns the height of the texture in pixels
    fn height(&self) -> usize {
        let (_width, height) = self.image.borrow().image_dimensions();
        height
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: isize, y: isize, w: isize, h: isize) -> Rect {
        Rect::new(Point::new(x, y), Size::new(w, h))
    }

    /// An image whose pixel at (x, y) is `y * 100 + x + 1`.
    fn numbered(width: usize, height: usize) -> Image {
        let mut image = Image::new(width, height);
        for y in 0..height {
            for x in 0..width {
                *image.pixel_mut(x, y) = (y * 100 + x + 1) as u32;
            }
        }
        image
    }

    fn row(image: &Image, y: usize) -> Vec<u32> {
        (0..image.image_dimensions().0)
            .map(|x| *image.pixel(x, y))
            .collect()
    }

    #[test]
    fn a_pixel_buffer_of_the_wrong_size_is_refused_not_trusted() {
        assert!(Image::try_from_raw(2, 2, vec![0; 16]).is_ok());
        let short = Image::try_from_raw(2, 2, vec![0; 15]).unwrap_err();
        assert_eq!(
            short,
            ImageSizeError {
                width: 2,
                height: 2,
                len: 15,
                expected: Some(16)
            }
        );
        assert!(Image::try_from_raw(2, 2, vec![0; 17]).is_err());
        // Dimensions whose byte count does not fit in a usize at all.
        let huge = Image::try_from_raw(usize::MAX, 2, vec![]).unwrap_err();
        assert_eq!(huge.expected, None);
        assert!(huge.to_string().contains("too large"));
    }

    #[test]
    #[should_panic(expected = "takes 16 bytes")]
    fn from_raw_panics_on_a_buffer_of_the_wrong_size() {
        let _ = Image::from_raw(2, 2, vec![0; 4]);
    }

    #[test]
    #[should_panic(expected = "does not fit in memory")]
    fn an_image_too_large_to_describe_is_not_made() {
        let _ = Image::new(usize::MAX / 2, 3);
    }

    /// An implementation whose storage is shorter than its dimensions say, the
    /// way an image from the mux with inconsistent fields would be.
    struct Short;

    impl BitmapImage for Short {
        fn pixel_bytes(&self) -> &[u8] {
            &[0; 8]
        }
        fn pixel_bytes_mut(&mut self) -> &mut [u8] {
            unreachable!()
        }
        fn image_dimensions(&self) -> (usize, usize) {
            (1000, 1000)
        }
    }

    #[test]
    #[should_panic(expected = "call for 4000000")]
    fn storage_shorter_than_the_dimensions_panics_instead_of_reading_past_it() {
        let _ = Short.pixel_data_slice();
    }

    #[test]
    #[should_panic(expected = "call for 4000000")]
    fn every_accessor_checks_the_storage_not_just_one() {
        let _ = Short.pixels();
    }

    #[test]
    #[should_panic]
    fn a_pixel_outside_the_image_panics_in_release_builds_too() {
        let image = Image::new(4, 4);
        let _ = image.pixel(4, 0);
    }

    #[test]
    #[should_panic]
    fn a_row_range_past_the_end_panics() {
        let image = Image::new(4, 4);
        let _ = image.horizontal_pixel_range(2, 5, 0);
    }

    #[test]
    #[should_panic]
    fn a_reversed_row_range_panics() {
        let image = Image::new(4, 4);
        let _ = image.horizontal_pixel_range(3, 2, 0);
    }

    #[test]
    fn rows_and_pixels_agree_with_the_layout() {
        let image = numbered(4, 3);
        assert_eq!(image.horizontal_pixel_range(1, 3, 2), &[202, 203]);
        assert_eq!(*image.pixel(3, 1), 104);
        assert_eq!(image.pixels().len(), 12);
        assert_eq!(image.pixel_data_slice().len(), 48);
    }

    #[test]
    fn clear_rect_fills_only_the_part_inside() {
        let mut image = Image::new(4, 4);
        image.clear_rect(rect(-2, -2, 4, 4), SrgbaPixel::rgba(0, 0, 0, 0xff));
        let filled = |image: &Image, x, y| *image.pixel(x, y) != 0;
        assert!(filled(&image, 0, 0) && filled(&image, 1, 1));
        assert!(!filled(&image, 2, 1) && !filled(&image, 1, 2));
    }

    #[test]
    fn clear_rect_outside_the_image_does_nothing() {
        let mut image = Image::new(4, 4);
        for outside in [
            rect(-10, 0, 5, 4),
            rect(0, -10, 4, 5),
            rect(4, 0, 3, 3),
            rect(0, 4, 3, 3),
            rect(100, 100, 10, 10),
            rect(2, 2, 0, 5),
            rect(2, 2, -3, 3),
        ] {
            image.clear_rect(outside, SrgbaPixel::rgba(1, 2, 3, 4));
        }
        assert!(image.pixels().iter().all(|p| *p == 0));
    }

    #[test]
    fn draw_image_copies_a_source_rectangle_to_the_place_asked_for() {
        let src = numbered(4, 4);
        let mut dest = Image::new(6, 6);
        dest.draw_image(Point::new(1, 2), Some(rect(1, 1, 2, 2)), &src);
        assert_eq!(&row(&dest, 2)[1..3], &[102, 103]);
        assert_eq!(&row(&dest, 3)[1..3], &[202, 203]);
        assert_eq!(row(&dest, 1), vec![0; 6]);
        assert_eq!(*dest.pixel(3, 2), 0);
    }

    #[test]
    fn draw_image_of_the_whole_source_by_default() {
        let src = numbered(2, 2);
        let mut dest = Image::new(3, 3);
        dest.draw_image(Point::new(0, 0), None, &src);
        assert_eq!(row(&dest, 0), vec![1, 2, 0]);
        assert_eq!(row(&dest, 1), vec![101, 102, 0]);
        assert_eq!(row(&dest, 2), vec![0, 0, 0]);
    }

    #[test]
    fn draw_image_clips_at_every_edge_of_the_destination_and_keeps_the_rest_in_place() {
        let src = numbered(3, 3);
        // Hanging off the left and top: the visible part is the bottom right
        // of the source, not the top left shifted.
        let mut dest = Image::new(3, 3);
        dest.draw_image(Point::new(-1, -1), None, &src);
        assert_eq!(row(&dest, 0), vec![102, 103, 0]);
        assert_eq!(row(&dest, 1), vec![202, 203, 0]);
        assert_eq!(row(&dest, 2), vec![0, 0, 0]);

        // Hanging off the right and bottom.
        let mut dest = Image::new(3, 3);
        dest.draw_image(Point::new(2, 2), None, &src);
        assert_eq!(row(&dest, 2), vec![0, 0, 1]);
        assert_eq!(row(&dest, 1), vec![0, 0, 0]);
    }

    #[test]
    fn draw_image_with_a_source_rectangle_larger_than_the_source() {
        let src = numbered(2, 2);
        let mut dest = Image::new(5, 5);
        // The rectangle reaches 3 pixels left of and 3 above the source, and
        // past its right and bottom: only the part that exists is copied, in
        // its place relative to the rectangle.
        dest.draw_image(Point::new(0, 0), Some(rect(-3, -3, 8, 8)), &src);
        assert_eq!(*dest.pixel(3, 3), 1);
        assert_eq!(*dest.pixel(4, 3), 2);
        assert_eq!(*dest.pixel(3, 4), 101);
        assert_eq!(*dest.pixel(4, 4), 102);
        assert_eq!(*dest.pixel(0, 0), 0);
    }

    #[test]
    fn draw_image_leaves_the_destination_alone_when_nothing_overlaps() {
        let src = numbered(2, 2);
        for (at, from) in [
            (Point::new(10, 10), None),
            (Point::new(-10, 0), None),
            (Point::new(0, 0), Some(rect(5, 5, 2, 2))),
            (Point::new(0, 0), Some(rect(-5, -5, 2, 2))),
            (Point::new(0, 0), Some(rect(0, 0, 0, 0))),
            (Point::new(isize::MAX, isize::MAX), None),
            (Point::new(isize::MIN, isize::MIN), None),
            (Point::new(0, 0), Some(rect(isize::MAX, isize::MAX, 2, 2))),
            (Point::new(0, 0), Some(rect(isize::MIN, isize::MIN, 2, 2))),
            (
                Point::new(0, 0),
                Some(rect(isize::MIN, isize::MIN, isize::MAX, isize::MAX)),
            ),
        ] {
            let mut dest = Image::new(3, 3);
            dest.draw_image(at, from, &src);
            assert!(dest.pixels().iter().all(|p| *p == 0), "{at:?} {from:?}");
        }
    }

    #[test]
    fn a_source_rectangle_of_enormous_size_is_cut_to_the_source() {
        let src = numbered(2, 2);
        let mut dest = Image::new(3, 3);
        dest.draw_image(
            Point::new(0, 0),
            Some(rect(-1, -1, isize::MAX, isize::MAX)),
            &src,
        );
        // The source starts one pixel in from the corner of the rectangle.
        assert_eq!(*dest.pixel(1, 1), *src.pixel(0, 0));
        assert_eq!(*dest.pixel(2, 2), *src.pixel(1, 1));
        assert_eq!(*dest.pixel(0, 0), 0);
    }

    #[test]
    fn overlap_is_empty_for_touching_rectangles_and_does_not_overflow() {
        assert_eq!(overlap(&rect(0, 0, 2, 2), &rect(2, 0, 2, 2)), None);
        assert_eq!(overlap(&rect(0, 0, 2, 2), &rect(0, 2, 2, 2)), None);
        assert_eq!(
            overlap(&rect(0, 0, 3, 3), &rect(1, 1, 5, 5)),
            Some(rect(1, 1, 2, 2))
        );
        assert_eq!(overlap(&rect(isize::MAX, 0, 5, 5), &rect(0, 0, 3, 3)), None);
        assert_eq!(overlap(&rect(isize::MIN, 0, 5, 5), &rect(0, 0, 3, 3)), None);
    }

    #[test]
    fn the_storage_is_aligned_for_pixels() {
        for width in 1..9 {
            let image = Image::new(width, 3);
            assert_eq!(image.pixels().len(), width * 3);
        }
    }
}

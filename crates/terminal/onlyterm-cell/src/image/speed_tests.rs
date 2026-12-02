use super::*;

fn animated() -> ImageData {
    ImageData::with_data(ImageDataType::EncodedFile(vec![1, 2, 3]))
}

#[test]
fn an_image_plays_at_the_speed_of_its_file_unless_told_otherwise() {
    assert_eq!(animated().speed(), 1.0);
}

#[test]
fn the_speed_is_kept_with_the_image_before_it_is_decoded() {
    // The data is still the bytes of the file: there are no frames to scale.
    let image = animated();

    assert!(image.set_speed(2.5));

    assert_eq!(image.speed(), 2.5);
    assert!(matches!(&*image.data(), ImageDataType::EncodedFile(_)));
}

#[test]
fn a_speed_that_would_stop_or_break_the_animation_is_refused() {
    let image = animated();
    image.set_speed(2.0);

    for bad in [0.0, -1.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        assert!(!image.set_speed(bad), "{bad}");
        assert_eq!(image.speed(), 2.0, "{bad} changed the speed");
    }
}

#[test]
fn the_speed_is_not_part_of_what_the_image_is() {
    let a = animated();
    let b = animated();
    b.set_speed(4.0);

    assert_eq!(a, b);
    assert_eq!(a.hash(), b.hash());
}

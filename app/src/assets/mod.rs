use std::{io::Cursor, sync::LazyLock};

use iced::widget::image;

fn decode_rgba_handle(bytes: &[u8]) -> image::Handle {
    let reader = ::image::ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .expect("embedded image format should be recognized");

    let decoded = reader
        .decode()
        .expect("embedded image should decode")
        .into_rgba8();
    let (width, height) = decoded.dimensions();
    image::Handle::from_rgba(width, height, decoded.into_raw())
}

pub static POMPEII_BG: LazyLock<image::Handle> =
    LazyLock::new(|| decode_rgba_handle(include_bytes!("pompeii.jpg")));

pub static SERVER_BG: LazyLock<image::Handle> =
    LazyLock::new(|| decode_rgba_handle(include_bytes!("server_bg.jpg")));

#[allow(dead_code)]
pub mod icons {
    use iced::widget::svg::Handle;
    use std::sync::LazyLock;

    macro_rules! icon {
        ($name:ident, $file:literal) => {
            pub static $name: LazyLock<Handle> =
                LazyLock::new(|| Handle::from_memory(include_bytes!($file).as_slice()));
        };
    }

    icon!(CHECK_CIRCLE, "icons/check-circle.svg");
    icon!(PLAY, "icons/play.svg");
    icon!(SETTINGS_02, "icons/settings-02.svg");
    icon!(X_CIRCLE, "icons/x-circle.svg");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_backgrounds_decode_into_rgba_handles() {
        assert!(matches!(
            &*POMPEII_BG,
            image::Handle::Rgba {
                width: 1280,
                height: 720,
                ..
            }
        ));
        assert!(matches!(
            &*SERVER_BG,
            image::Handle::Rgba {
                width: 2294,
                height: 961,
                ..
            }
        ));
    }
}

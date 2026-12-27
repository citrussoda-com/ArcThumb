//! Why a file can't be shown, in the few categories that mean something
//! to the user.
//!
//! The readers and decoders report errors as `Box<dyn Error>`, worded
//! for the log. The preview pane has room for one short sentence, so
//! [`Failure::of`] sorts those errors into a [`Failure`].

use std::error::Error;
use std::fmt;
use std::io;

use image::ImageError;
use sevenz_rust2::{EncoderMethod, Error as SevenZError};
use unrar::error::{Code, UnrarError};
use zip::result::ZipError;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Failure {
    /// Encrypted, which ArcThumb doesn't support.
    Password,
    /// The archive holds no image of an enabled type.
    NoImages,
    /// There may be images, but none that counts as the cover.
    NoCover,
    /// Over one of the `limits`.
    TooLarge,
    /// An archive or image format, or a compression method, that
    /// ArcThumb can't read.
    Unsupported,
    /// HEIC, on a PC without the Windows extensions for it.
    NeedsExtension,
    /// Everything else. Usually the file is damaged.
    Unreadable,
}

impl Failure {
    /// An error of this category. `detail` is for the log.
    pub fn because(self, detail: impl Into<String>) -> Box<dyn Error + Send + Sync> {
        Box::new(Because(self, detail.into()))
    }

    /// The category of an error from `archive` or `decode`.
    pub fn of(error: &(dyn Error + 'static)) -> Self {
        if let Some(Because(failure, _)) = error.downcast_ref() {
            *failure
        } else if let Some(e) = error.downcast_ref::<io::Error>() {
            // Errors pass through `io::Error` when a reader wraps another.
            e.get_ref().map_or(Self::Unreadable, |e| Self::of(e))
        } else if let Some(e) = error.downcast_ref() {
            Self::of_zip(e)
        } else if let Some(e) = error.downcast_ref() {
            Self::of_sevenz(e)
        } else if let Some(e) = error.downcast_ref() {
            Self::of_rar(e)
        } else if let Some(e) = error.downcast_ref() {
            Self::of_image(e)
        } else {
            Self::Unreadable
        }
    }

    fn of_zip(error: &ZipError) -> Self {
        match error {
            ZipError::UnsupportedArchive(ZipError::PASSWORD_REQUIRED)
            | ZipError::InvalidPassword => Self::Password,
            ZipError::UnsupportedArchive(_) | ZipError::CompressionMethodNotSupported(_) => {
                Self::Unsupported
            }
            ZipError::Io(e) => Self::of(e),
            _ => Self::Unreadable,
        }
    }

    fn of_sevenz(error: &SevenZError) -> Self {
        match error {
            SevenZError::PasswordRequired | SevenZError::MaybeBadPassword(_) => Self::Password,
            // What an encrypted archive gives without the crate's
            // `aes256` feature.
            SevenZError::UnsupportedCompressionMethod(method)
                if method == EncoderMethod::AES256_SHA256.name() =>
            {
                Self::Password
            }
            SevenZError::UnsupportedCompressionMethod(_)
            | SevenZError::UnsupportedVersion { .. }
            | SevenZError::ExternalUnsupported
            | SevenZError::Unsupported(_) => Self::Unsupported,
            SevenZError::MaxMemLimited { .. } => Self::TooLarge,
            SevenZError::Io(e, _) => Self::of(e),
            _ => Self::Unreadable,
        }
    }

    fn of_rar(error: &UnrarError) -> Self {
        match error.code {
            Code::MissingPassword | Code::BadPassword => Self::Password,
            Code::UnknownFormat => Self::Unsupported,
            _ => Self::Unreadable,
        }
    }

    fn of_image(error: &ImageError) -> Self {
        match error {
            ImageError::Limits(_) => Self::TooLarge,
            ImageError::Unsupported(_) => Self::Unsupported,
            ImageError::IoError(e) => Self::of(e),
            _ => Self::Unreadable,
        }
    }
}

/// An error whose category is known where it is raised.
#[derive(Debug)]
struct Because(Failure, String);

impl fmt::Display for Because {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.1)
    }
}

impl Error for Because {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_category_survives_being_wrapped() {
        let io = || io::Error::other(Failure::TooLarge.because("too big"));
        assert_eq!(Failure::of(&io()), Failure::TooLarge);
        assert_eq!(Failure::of(&ZipError::Io(io())), Failure::TooLarge);
        assert_eq!(Failure::of(&SevenZError::from(io())), Failure::TooLarge);
        assert_eq!(Failure::of(&ImageError::IoError(io())), Failure::TooLarge);
    }

    #[test]
    fn other_errors_are_unreadable() {
        let plain: Box<dyn Error> = "something".into();
        assert_eq!(Failure::of(&*plain), Failure::Unreadable);
        let eof = io::Error::from(io::ErrorKind::UnexpectedEof);
        assert_eq!(Failure::of(&eof), Failure::Unreadable);
    }
}

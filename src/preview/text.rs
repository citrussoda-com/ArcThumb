//! The few words the preview pane shows.
//!
//! The settings GUI has its texts translated through Slint, which the
//! DLL doesn't contain. The language is chosen the same way: the
//! `Language` registry value, then the Windows display languages.

use windows::core::{PCWSTR, w};
use winreg::RegKey;
use winreg::enums::HKEY_CURRENT_USER;

use crate::failure::Failure;
use crate::language::os_preferred_ui_languages;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Text {
    English,
    Japanese,
}

impl Text {
    pub fn current() -> Self {
        RegKey::predef(HKEY_CURRENT_USER)
            .open_subkey("Software\\ArcThumb")
            .and_then(|key| key.get_value::<String, _>("Language"))
            .ok()
            .and_then(|tag| Self::from_tag(&tag))
            .or_else(|| {
                os_preferred_ui_languages()
                    .iter()
                    .find_map(|tag| Self::from_tag(tag))
            })
            .unwrap_or(Self::English)
    }

    /// Accepts the same spellings as the settings GUI.
    fn from_tag(tag: &str) -> Option<Self> {
        let language = tag.split(['-', '_']).next().unwrap_or(tag);
        match language.to_ascii_lowercase().as_str() {
            "en" | "english" => Some(Self::English),
            "ja" | "jp" | "japanese" => Some(Self::Japanese),
            _ => None,
        }
    }

    /// The font Windows itself uses for this language.
    pub fn font(self) -> PCWSTR {
        match self {
            Self::English => w!("Segoe UI"),
            Self::Japanese => w!("Yu Gothic UI"),
        }
    }

    /// `total` images in the archive, of which the first `shown` are
    /// listed.
    pub fn count(self, shown: usize, total: usize) -> String {
        match self {
            Self::English if shown < total => format!("First {shown} of {total} images"),
            Self::English => format!("{total} images"),
            Self::Japanese if shown < total => format!("画像 {total}枚のうち最初の{shown}枚"),
            Self::Japanese => format!("画像 {total}枚"),
        }
    }

    pub fn loading(self) -> &'static str {
        match self {
            Self::English => "Loading",
            Self::Japanese => "読み込み中",
        }
    }

    pub fn back(self) -> &'static str {
        match self {
            Self::English => "Back to list",
            Self::Japanese => "一覧に戻る",
        }
    }

    pub fn unreadable(self) -> &'static str {
        match self {
            Self::English => "This image can't be shown",
            Self::Japanese => "この画像は表示できません",
        }
    }

    /// Shown instead of the images when there is nothing to show.
    pub fn failure(self, failure: Failure) -> &'static str {
        match (self, failure) {
            (Self::English, Failure::Password) => "This file is protected by a password",
            (Self::English, Failure::NoImages) => "This file has no images to show",
            (Self::English, Failure::NoCover) => "No cover image found",
            (Self::English, Failure::TooLarge) => "Too large to preview",
            (Self::English, Failure::Unsupported) => "This format is not supported",
            (Self::English, Failure::NeedsExtension) => {
                "Windows needs an extension to show HEIC images.\nSee the ArcThumb settings."
            }
            (Self::English, Failure::Unreadable) => "This file can't be read. It may be damaged.",
            (Self::Japanese, Failure::Password) => "パスワードで保護されています",
            (Self::Japanese, Failure::NoImages) => "表示できる画像がありません",
            (Self::Japanese, Failure::NoCover) => "表紙の画像が見つかりません",
            (Self::Japanese, Failure::TooLarge) => "大きすぎるため表示できません",
            (Self::Japanese, Failure::Unsupported) => "対応していない形式です",
            (Self::Japanese, Failure::NeedsExtension) => {
                "HEIC画像の表示にはWindowsの拡張機能が必要です。\nArcThumbの設定画面をご覧ください。"
            }
            (Self::Japanese, Failure::Unreadable) => {
                "ファイルを読み取れません。\n壊れている可能性があります。"
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn languages_match_by_their_base() {
        assert_eq!(Text::from_tag("ja-JP"), Some(Text::Japanese));
        assert_eq!(Text::from_tag("JA"), Some(Text::Japanese));
        assert_eq!(Text::from_tag("en-GB"), Some(Text::English));
        assert_eq!(Text::from_tag("fr-FR"), None);
    }

    #[test]
    fn the_count_says_when_the_list_is_cut_short() {
        assert_eq!(Text::English.count(15, 15), "15 images");
        assert_eq!(Text::English.count(300, 1200), "First 300 of 1200 images");
        assert_eq!(Text::Japanese.count(15, 15), "画像 15枚");
        assert_eq!(
            Text::Japanese.count(300, 1200),
            "画像 1200枚のうち最初の300枚"
        );
    }
}

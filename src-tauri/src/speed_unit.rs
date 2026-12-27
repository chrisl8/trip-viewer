//! The unit speeds are shown in: the user's choice, and what "Automatic"
//! means on this computer.

use crate::app_settings::AppSettingsHandle;
use crate::error::AppError;
use serde::{Deserialize, Serialize};
use tauri::State;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SpeedUnit {
    #[default]
    Auto,
    Kmh,
    Mph,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SpeedUnitInfo {
    saved: SpeedUnit,
    /// Never `Auto`.
    auto: SpeedUnit,
}

#[tauri::command]
pub async fn get_speed_unit(
    settings: State<'_, AppSettingsHandle>,
) -> Result<SpeedUnitInfo, AppError> {
    Ok(SpeedUnitInfo {
        saved: settings.read().speed_unit,
        auto: unit_for_locale(system_locale().as_deref().unwrap_or("")),
    })
}

#[tauri::command]
pub fn set_speed_unit(
    unit: SpeedUnit,
    settings: State<'_, AppSettingsHandle>,
) -> Result<(), AppError> {
    settings.update(|s| s.speed_unit = unit)
}

/// Countries with mph on their road signs. Without a region, stay with mph,
/// which is what the app showed before there was a choice.
fn unit_for_locale(locale: &str) -> SpeedUnit {
    match region(locale).as_deref() {
        None | Some("US" | "GB" | "LR" | "MM") => SpeedUnit::Mph,
        Some(_) => SpeedUnit::Kmh,
    }
}

/// The region in `hu_HU.UTF-8`, `zh-Hant-TW` or `en_US@rg=gbzzzz`.
fn region(locale: &str) -> Option<String> {
    // macOS adds this when the region was chosen apart from the language.
    if let Some((_, rg)) = locale.split_once("rg=") {
        return rg.get(..2).map(str::to_uppercase);
    }
    let name = locale.split(['.', '@']).next()?;
    name.split(['_', '-'])
        .skip(1)
        .find(|part| match part.len() {
            2 => part.bytes().all(|b| b.is_ascii_alphabetic()),
            3 => part.bytes().all(|b| b.is_ascii_digit()),
            _ => false,
        })
        .map(str::to_uppercase)
}

// These ask for the region's formats rather than the display language, because
// many people outside the US use an English system.

#[cfg(target_os = "linux")]
fn system_locale() -> Option<String> {
    ["LC_ALL", "LC_MEASUREMENT", "LANG"]
        .iter()
        .find_map(|name| std::env::var(name).ok().filter(|v| !v.is_empty()))
}

#[cfg(target_os = "macos")]
fn system_locale() -> Option<String> {
    let out = std::process::Command::new("/usr/bin/defaults")
        .args(["read", "-g", "AppleLocale"])
        .output()
        .ok()?;
    Some(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

#[cfg(windows)]
fn system_locale() -> Option<String> {
    use windows_sys::Win32::Globalization::GetUserDefaultLocaleName;
    let mut name = [0u16; 85]; // LOCALE_NAME_MAX_LENGTH
    // SAFETY: the buffer is writable for the length passed with it.
    let len = unsafe { GetUserDefaultLocaleName(name.as_mut_ptr(), name.len() as i32) };
    // The length counts the closing zero, and is 0 on failure.
    let len = usize::try_from(len).ok()?.checked_sub(1)?;
    Some(String::from_utf16_lossy(&name[..len]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn automatic_follows_the_region_not_the_language() {
        for mph in ["en_US.UTF-8", "en-US", "en_GB", "cy-GB", "my_MM", "en_LR", "en_HU@rg=uszzzz"] {
            assert_eq!(unit_for_locale(mph), SpeedUnit::Mph, "{mph}");
        }
        for kmh in ["hu_HU.UTF-8", "en-HU", "de_DE@euro", "zh-Hant-TW", "es-419", "en_US@rg=huzzzz"] {
            assert_eq!(unit_for_locale(kmh), SpeedUnit::Kmh, "{kmh}");
        }
    }

    #[test]
    fn automatic_stays_with_mph_when_there_is_no_region() {
        for unknown in ["", "C", "C.UTF-8", "POSIX", "en", "sr-Latn"] {
            assert_eq!(unit_for_locale(unknown), SpeedUnit::Mph, "{unknown}");
        }
    }

    #[test]
    fn settings_saved_before_this_existed_mean_automatic() {
        let settings: crate::app_settings::AppSettings = serde_json::from_str("{}").unwrap();
        assert_eq!(settings.speed_unit, SpeedUnit::Auto);
    }
}

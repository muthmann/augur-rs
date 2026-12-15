use egui::Color32;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScaleBarPosition {
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ScaleBarSettings {
    pub show: bool,
    pub position: ScaleBarPosition,
    pub color: Color32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ScaleBarSpec {
    pub length_um: f64,
    pub label: String,
    pub screen_width: f32,
}

impl Default for ScaleBarSettings {
    fn default() -> Self {
        Self {
            show: false,
            position: ScaleBarPosition::BottomRight,
            color: Color32::WHITE,
        }
    }
}

pub fn compute_scale_bar(
    nm_per_pixel: f64,
    screen_pixels_per_sensor_pixel: f32,
) -> Option<ScaleBarSpec> {
    if nm_per_pixel <= 0.0 || screen_pixels_per_sensor_pixel <= 0.0 {
        return None;
    }

    const MIN_SCREEN_WIDTH: f32 = 48.0;
    const MAX_SCREEN_WIDTH: f32 = 180.0;
    const TARGET_SCREEN_WIDTH: f32 = 96.0;
    const MANTISSAS: [f64; 3] = [1.0, 2.0, 5.0];

    let candidates = (-1..=9).flat_map(|exp| {
        MANTISSAS
            .into_iter()
            .map(move |mantissa| mantissa * 10f64.powi(exp))
    });

    let mut best_in_range: Option<ScaleBarSpec> = None;
    let mut nearest_to_target: Option<ScaleBarSpec> = None;

    for candidate in candidates {
        let spec = scale_bar_spec(candidate, nm_per_pixel, screen_pixels_per_sensor_pixel);

        if nearest_to_target.as_ref().is_none_or(|best| {
            (spec.screen_width - TARGET_SCREEN_WIDTH).abs()
                < (best.screen_width - TARGET_SCREEN_WIDTH).abs()
        }) {
            nearest_to_target = Some(spec.clone());
        }

        if (MIN_SCREEN_WIDTH..=MAX_SCREEN_WIDTH).contains(&spec.screen_width)
            && best_in_range.as_ref().is_none_or(|best| {
                (spec.screen_width - TARGET_SCREEN_WIDTH).abs()
                    < (best.screen_width - TARGET_SCREEN_WIDTH).abs()
            })
        {
            best_in_range = Some(spec);
        }
    }

    best_in_range.or(nearest_to_target)
}

/// Suffix appended to every physical reading taken from an unconfirmed pixel
/// scale. See [`UNCALIBRATED_TOOLTIP`] for the long form.
pub const UNCALIBRATED_SUFFIX: &str = " (uncal.)";

pub const UNCALIBRATED_TOOLTIP: &str = "Uncalibrated: this length uses the default pixel scale, not a calibrated measurement for your optics. Set the physical scale under Settings ▸ Pixel scale (nm/px), then tick \"Calibrated for this setup\".";

/// Decorate a physical reading with its calibration provenance.
pub fn calibration_suffix(calibrated: bool) -> &'static str {
    if calibrated {
        ""
    } else {
        UNCALIBRATED_SUFFIX
    }
}

/// The sensor-to-sample scale together with whether anyone has confirmed it
/// for this setup. The two travel as one value so no readout can print
/// micrometres while forgetting to say where the scale came from.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PixelScale {
    pub nm_per_pixel: f64,
    pub calibrated: bool,
}

impl Default for PixelScale {
    fn default() -> Self {
        Self {
            nm_per_pixel: augur_core::config::GlobalSettingsConfig::DEFAULT_NM_PER_PIXEL,
            calibrated: false,
        }
    }
}

impl PixelScale {
    pub fn micrometers(self, pixels: f64) -> f64 {
        pixels * self.nm_per_pixel / 1_000.0
    }

    pub fn format_length(self, pixels: f64) -> String {
        format_physical_length_nm(pixels * self.nm_per_pixel)
    }

    pub fn suffix(self) -> &'static str {
        calibration_suffix(self.calibrated)
    }
}

/// Format a physical length given in nanometers using auto-scaled SI units
/// (`nm`, `µm`, `mm`, or `m`).
pub fn format_physical_length_nm(length_nm: f64) -> String {
    let abs = length_nm.abs();
    let (value, unit) = if abs < 1_000.0 {
        (length_nm, "nm")
    } else if abs < 1_000_000.0 {
        (length_nm / 1_000.0, "\u{00B5}m")
    } else if abs < 1_000_000_000.0 {
        (length_nm / 1_000_000.0, "mm")
    } else {
        (length_nm / 1_000_000_000.0, "m")
    };

    if (value - value.round()).abs() < 1e-6 {
        format!("{value:.0} {unit}")
    } else if (value * 10.0 - (value * 10.0).round()).abs() < 1e-5 {
        format!("{value:.1} {unit}")
    } else {
        format!("{value:.2} {unit}")
    }
}

fn scale_bar_label(length_um: f64) -> String {
    format_physical_length_nm(length_um * 1_000.0)
}

fn scale_bar_spec(
    length_um: f64,
    nm_per_pixel: f64,
    screen_pixels_per_sensor_pixel: f32,
) -> ScaleBarSpec {
    let sensor_pixels = length_um * 1_000.0 / nm_per_pixel;
    let screen_width = sensor_pixels as f32 * screen_pixels_per_sensor_pixel;
    ScaleBarSpec {
        length_um,
        label: scale_bar_label(length_um),
        screen_width,
    }
}

#[cfg(test)]
mod tests {
    use super::{compute_scale_bar, format_physical_length_nm, ScaleBarSettings};

    #[test]
    fn scale_bar_is_hidden_by_default() {
        assert!(!ScaleBarSettings::default().show);
    }

    #[test]
    fn formats_physical_lengths_across_si_units() {
        assert_eq!(format_physical_length_nm(250.0), "250 nm");
        assert_eq!(format_physical_length_nm(2_500.0), "2.5 \u{00B5}m");
        assert_eq!(format_physical_length_nm(500_000.0), "500 \u{00B5}m");
        assert_eq!(format_physical_length_nm(2_000_000.0), "2 mm");
        assert_eq!(format_physical_length_nm(1_500_000_000.0), "1.5 m");
    }

    #[test]
    fn picks_reasonable_screen_width() {
        let bar = compute_scale_bar(100.0, 1.5).expect("scale bar should exist");
        assert!(bar.screen_width > 0.0);
    }

    #[test]
    fn keeps_scale_bar_visible_for_imx636_pixel_pitch() {
        let bar = compute_scale_bar(4_860.0, 0.625).expect("scale bar should exist");
        assert!((48.0..=180.0).contains(&bar.screen_width));
        assert!(bar.length_um >= 200.0);
    }

    #[test]
    fn scales_to_meters_for_macro_optics() {
        let bar = compute_scale_bar(10_000_000.0, 1.0).expect("scale bar should exist");
        assert!((48.0..=180.0).contains(&bar.screen_width));
        assert!(bar.label.ends_with(" mm") || bar.label.ends_with(" m"));
    }
}

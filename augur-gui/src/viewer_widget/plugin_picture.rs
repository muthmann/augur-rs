//! A picture from a plugin in place of the host's own preview image.

use augur_core::pipeline::PreviewFrame;
use egui::TextureHandle;

/// What the viewer needs to offer and show pictures from plugins.
#[derive(Clone, Default)]
pub(crate) struct PluginPictures {
    pub(crate) choices: Vec<PluginPictureChoice>,
    /// Picture for the chosen view, when there is one.
    pub(crate) shown: Option<PluginPicture>,
    /// Why the chosen view shows the host's image instead.
    pub(crate) problem: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PluginPictureChoice {
    pub(crate) view_id: String,
    pub(crate) title: String,
    pub(crate) plugin: String,
}

#[derive(Clone)]
pub(crate) struct PluginPicture {
    pub(crate) view_id: String,
    pub(crate) texture: TextureHandle,
    pub(crate) size: [usize; 2],
    pub(crate) time_span_us: Option<[u64; 2]>,
}

impl PluginPictures {
    pub(crate) fn choice(&self, view_id: &str) -> Option<&PluginPictureChoice> {
        self.choices.iter().find(|choice| choice.view_id == view_id)
    }

    /// The picture to draw over the area of `frame`, or why there is none.
    pub(crate) fn picture_for(
        &self,
        view_id: &str,
        frame: &PreviewFrame,
    ) -> Result<&PluginPicture, String> {
        let picture = self
            .shown
            .as_ref()
            .filter(|picture| picture.view_id == view_id)
            .ok_or_else(|| {
                self.problem
                    .clone()
                    .unwrap_or_else(|| "The plugin has not sent an image yet.".into())
            })?;
        if covers_sensor(picture.size, [frame.width as usize, frame.height as usize]) {
            Ok(picture)
        } else {
            Err(format!(
                "The plugin's image has {} x {} px and does not match the {} x {} px sensor. \
                 Open it as a tab instead.",
                picture.size[0], picture.size[1], frame.width, frame.height
            ))
        }
    }
}

impl PluginPicture {
    /// How far the picture lags behind the frame the viewer works with, when
    /// that is more than the time the picture itself covers.
    pub(crate) fn lag_note(&self, frame_end_us: u64) -> Option<String> {
        let [start, end] = self.time_span_us?;
        let tolerance = end.saturating_sub(start).max(1);
        if frame_end_us.abs_diff(end) <= tolerance {
            return None;
        }
        let ms = frame_end_us.abs_diff(end) as f64 / 1e3;
        Some(if frame_end_us > end {
            format!("image {ms:.0} ms behind")
        } else {
            format!("image {ms:.0} ms ahead")
        })
    }
}

/// Overlays, ruler, and ROI work in sensor pixels, so the picture has to show
/// the same area. A smaller picture of it is fine; one with another shape is
/// a crop or a rotation. Rounding may cost it one pixel per side.
fn covers_sensor([width, height]: [usize; 2], [sensor_w, sensor_h]: [usize; 2]) -> bool {
    if width == 0 || height == 0 || width > sensor_w || height > sensor_h {
        return false;
    }
    let expected_height = width as f64 * sensor_h as f64 / sensor_w as f64;
    (expected_height - height as f64).abs() <= 1.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_picture_covers_the_sensor_at_full_or_reduced_size_only() {
        assert!(covers_sensor([1280, 720], [1280, 720]));
        assert!(covers_sensor([640, 360], [1280, 720]));
        assert!(covers_sensor([427, 240], [1280, 720]));
        // A crop, a rotation, a different sensor, and nothing at all.
        assert!(!covers_sensor([300, 300], [1280, 720]));
        assert!(!covers_sensor([720, 1280], [1280, 720]));
        assert!(!covers_sensor([1920, 1080], [1280, 720]));
        assert!(!covers_sensor([0, 0], [1280, 720]));
    }

    #[test]
    fn a_lag_is_named_once_it_exceeds_the_time_the_picture_covers() {
        let ctx = egui::Context::default();
        let picture = PluginPicture {
            view_id: "view".into(),
            texture: ctx.load_texture("t", egui::ColorImage::example(), Default::default()),
            size: [1, 1],
            time_span_us: Some([10_000, 20_000]),
        };
        assert_eq!(picture.lag_note(20_000), None);
        assert_eq!(picture.lag_note(30_000), None);
        assert_eq!(
            picture.lag_note(50_000).as_deref(),
            Some("image 30 ms behind")
        );
        assert_eq!(
            picture.lag_note(5_000).as_deref(),
            Some("image 15 ms ahead")
        );
    }
}

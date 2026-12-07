//! The core module for defining and compiling print data

use std::num::NonZeroU8;

use crate::{
    commands::{
        ColorPower, DynamicCommandMode, RasterCommand, RasterCommands, VariousModeSettings,
    },
    media::{LabelType, Media},
    raster_image::RasterImage,
};

/// Cutting behavior for the automatic cutter unit
///
/// Controls when the printer's automatic blade cuts the media.
#[derive(Clone, Copy, Eq, PartialEq, Hash, Debug)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum CutBehavior {
    /// Don't cut at all (manual cutting required)
    NoCut,
    /// Cut after each page
    CutEach,
    /// Cut after every `n` pages
    ///
    /// If the total page count is not divisible by `n`,
    /// an additional cut will be added at the end.
    CutEvery(NonZeroU8),
    /// Cut only after the last page
    CutAtEnd,
}

/// Print job configuration
///
/// Represents a complete print job with image data and printer settings.
/// Created via the [`PrintJobBuilder`](crate::printjob::PrintJobBuilder).
///
/// # Defaults
///
/// - **Copies**: 1
/// - **High DPI**: `false` (300 DPI)
/// - **Compression**: `false` (not yet implemented)
/// - **Quality priority**: `true`
/// - **Cut behavior**:
///   - `CutEach` for continuous media
///   - `CutAtEnd` for die-cut labels
#[derive(Clone, PartialEq, Debug)]
pub struct PrintJob {
    /// Number of copies to print
    pub(crate) no_copies: NonZeroU8,
    /// Rasterized image data ready for printing
    pub(crate) raster_images: Vec<RasterImage>,
    /// Media type (e.g., C62, D24)
    pub(crate) media: Media,
    /// Use 600 DPI along the media feed direction
    pub(crate) high_dpi: bool,
    /// Use TIFF compression (not yet implemented, currently ignored)
    pub(crate) compressed: bool,
    /// Prioritize print quality over speed (no effect on two-color printing)
    pub(crate) quality_priority: bool,
    /// Automatic cutter behavior
    pub(crate) cut_behavior: CutBehavior,
}

/// Internal representation of print job parts
pub(crate) struct PrintJobParts {
    /// Printer initialization commands
    pub preamble: RasterCommands,
    /// Commands for each page to print
    pub page_data: Vec<RasterCommands>,
}

impl PrintJob {
    pub(crate) fn page_count(&self) -> usize {
        self.no_copies.get() as usize * self.raster_images.len()
    }

    pub(crate) fn into_parts(self) -> PrintJobParts {
        let mut page_data = Vec::new();

        for copy_no in 0..self.no_copies.get() {
            for (img_idx, raster_image) in self.raster_images.iter().enumerate() {
                use RasterCommand as RC;
                let page_no = copy_no as usize * self.raster_images.len() + img_idx;

                let mut page_commands = RasterCommands::default();

                page_commands.add(RC::SwitchDynamicCommandMode {
                    command_mode: DynamicCommandMode::Raster,
                });
                page_commands.add(RC::SwitchAutomaticStatusNotificationMode { notify: true });
                page_commands.add(RC::PrintInformation {
                    media: self.media,
                    quality_priority: match *raster_image {
                        RasterImage::Monochrome { .. } => self.quality_priority,
                        RasterImage::TwoColor { .. } => false,
                    },
                    recovery_on: true,
                    #[allow(clippy::cast_possible_truncation)]
                    no_lines: raster_image.height() as u32,
                    first_page: page_no == 0,
                });
                page_commands.add(RC::VariousMode(VariousModeSettings {
                    auto_cut: self.cut_behavior != CutBehavior::NoCut,
                }));
                match self.cut_behavior {
                    CutBehavior::CutEvery(n) => {
                        page_commands.add(RC::SpecifyPageNumber { cut_every: n.get() });
                    }
                    CutBehavior::CutEach => {
                        page_commands.add(RC::SpecifyPageNumber { cut_every: 1 });
                    }
                    _ => {}
                }
                page_commands.add(RC::ExpandedMode {
                    two_color: self.media.supports_color(),
                    cut_at_end: match self.cut_behavior {
                        CutBehavior::CutAtEnd => true,
                        CutBehavior::CutEvery(n) => !self.no_copies.get().is_multiple_of(n.get()),
                        _ => false,
                    },
                    high_dpi: self.high_dpi,
                });
                page_commands.add(RC::SpecifyMarginAmount {
                    margin_size: match self.media.label_type() {
                        LabelType::Continuous => 35,
                        // NOTE:
                        // According to the official raster command reference, the margin amount for die-cut labels is to be set to 0.
                        // However, there appears to be an no longer documented exception in the case of 12mm die-cut circular labels.
                        // As observed in PR #16 (using a QL800 printer) such labels requires a margin size of 35.
                        LabelType::DieCut if self.media == Media::D12 => 35,
                        LabelType::DieCut => 0,
                    },
                });
                page_commands.add(RC::SelectCompressionMode {
                    // TODO: Add support for compression
                    tiff_compression: false,
                });
                match raster_image {
                    RasterImage::Monochrome { black_layer } => {
                        for line in black_layer {
                            page_commands.add(RC::RasterGraphicsTransfer {
                                data: line.to_vec(),
                            });
                        }
                    }
                    RasterImage::TwoColor {
                        black_layer,
                        red_layer,
                    } => black_layer.iter().zip(red_layer.iter()).for_each(
                        |(black_line, red_line)| {
                            page_commands.add(RC::TwoColorRasterGraphicsTransfer {
                                data: black_line.to_vec(),
                                color_power: ColorPower::HighEnergy,
                            });
                            page_commands.add(RC::TwoColorRasterGraphicsTransfer {
                                data: red_line.to_vec(),
                                color_power: ColorPower::LowEnergy,
                            });
                        },
                    ),
                }
                if page_no == self.page_count() - 1 {
                    page_commands.add(RC::PrintWithFeed);
                } else {
                    page_commands.add(RC::Print);
                }
                page_data.push(page_commands);
            }
        }

        PrintJobParts {
            preamble: RasterCommands::create_preamble(),
            page_data,
        }
    }

    /// Compile the print job into raster command bytes
    ///
    /// Converts the image and settings into the binary format understood
    /// by Brother QL printers.
    /// This is useful if you want to send the resulting bytes directly to
    /// the printer via a TCP connection,
    ///
    /// # Example
    /// ```no_run
    /// # use brother_ql::printjob::PrintJobBuilder;
    /// # use brother_ql::media::Media;
    /// # use std::fs::File;
    /// # use std::io::Write;
    /// # fn example() -> Result<(), Box<dyn std::error::Error>> {
    /// # let image = image::open("label.png")?;
    /// let job = PrintJobBuilder::new(Media::C62)
    ///     .add_label(image)
    ///     .build()?;
    /// let bytes = job.compile();
    /// # // Save to file
    /// # let mut file = File::create("output.bin")?;
    /// # file.write_all(&bytes)?;
    /// # Ok(())
    /// # }
    /// ```
    #[must_use]
    pub fn compile(self) -> Vec<u8> {
        let parts = self.into_parts();
        let mut bytes = Vec::new();
        bytes.append(&mut parts.preamble.build());
        parts
            .page_data
            .into_iter()
            .for_each(|p| bytes.append(&mut p.build()));
        bytes
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{error::PrintJobCreationError, printjob::PrintJobBuilder};
    use image::{DynamicImage, RgbImage};

    /// Create a synthetic white image matching the given media dimensions
    fn test_image(media: Media) -> DynamicImage {
        let width = media.width_dots();
        let height = media.length_dots().unwrap_or(100);
        DynamicImage::ImageRgb8(RgbImage::from_pixel(
            width,
            height,
            image::Rgb([255, 255, 255]),
        ))
    }

    #[test]
    fn builder_preserves_all_settings() {
        let n3 = NonZeroU8::new(3).unwrap();
        let job = PrintJobBuilder::new(Media::C62)
            .copies(NonZeroU8::new(5).unwrap())
            .high_dpi(true)
            .compressed(true)
            .quality_priority(false)
            .cut_behavior(CutBehavior::CutEvery(n3))
            .add_label(test_image(Media::C62))
            .build()
            .unwrap();

        assert_eq!(job.no_copies.get(), 5);
        assert!(job.high_dpi);
        assert!(job.compressed);
        assert!(!job.quality_priority);
        assert_eq!(job.cut_behavior, CutBehavior::CutEvery(n3));
    }

    #[test]
    fn builder_settings_after_add_label_preserved() {
        let job = PrintJobBuilder::new(Media::C62)
            .add_label(test_image(Media::C62))
            .copies(NonZeroU8::new(3).unwrap())
            .high_dpi(true)
            .quality_priority(false)
            .cut_behavior(CutBehavior::NoCut)
            .build()
            .unwrap();

        assert_eq!(job.no_copies.get(), 3);
        assert!(job.high_dpi);
        assert!(!job.quality_priority);
        assert_eq!(job.cut_behavior, CutBehavior::NoCut);
    }

    #[test]
    fn add_label_does_not_reset_cut_behavior() {
        let job = PrintJobBuilder::new(Media::C62)
            .cut_behavior(CutBehavior::CutAtEnd)
            .add_label(test_image(Media::C62))
            .build()
            .unwrap();

        assert_eq!(job.cut_behavior, CutBehavior::CutAtEnd);
    }

    #[test]
    fn cut_every_nonzero_cannot_be_zero() {
        assert!(NonZeroU8::new(0).is_none());
    }

    #[test]
    fn builder_uses_defaults() {
        let job = PrintJobBuilder::new(Media::C62)
            .add_label(test_image(Media::C62))
            .build()
            .unwrap();
        assert_eq!(job.no_copies.get(), 1);
        assert!(!job.high_dpi);
        assert!(!job.compressed);
        assert!(job.quality_priority);
        assert_eq!(job.cut_behavior, CutBehavior::CutEach); // Continuous → CutEach
    }

    #[test]
    fn die_cut_defaults_to_cut_at_end() {
        let media = Media::D29x90;
        let job = PrintJobBuilder::new(media)
            .add_label(test_image(media))
            .build()
            .unwrap();
        assert_eq!(job.cut_behavior, CutBehavior::CutAtEnd);
    }

    #[test]
    fn die_cut_height_follows_feed_resolution() {
        let media = Media::D29x90;
        for (high_dpi, expected_height, rejected_height) in
            [(false, 991_u32, 1982), (true, 1982, 991)]
        {
            let build = |height| {
                let image = DynamicImage::ImageRgb8(RgbImage::from_pixel(
                    media.width_dots(),
                    height,
                    image::Rgb([255, 255, 255]),
                ));
                PrintJobBuilder::new(media)
                    .add_label(image)
                    .high_dpi(high_dpi)
                    .build()
            };

            let bytes = build(expected_height).unwrap().compile();
            let print_information = bytes
                .windows(11)
                .find(|window| window.starts_with(b"\x1biz"))
                .unwrap();
            assert_eq!(print_information[7..11], expected_height.to_le_bytes());
            let expanded_mode = bytes
                .windows(4)
                .find(|window| window.starts_with(b"\x1biK"))
                .unwrap();
            assert_eq!(expanded_mode[3] & 0x40 != 0, high_dpi);
            let raster_lines = bytes
                .windows(3)
                .filter(|window| *window == b"g\x00\x5a")
                .count();
            assert_eq!(raster_lines, expected_height as usize);

            let error = build(rejected_height).unwrap_err();
            let PrintJobCreationError::DimensionMismatch {
                expected_height: reported_height,
                actual_height,
                ..
            } = error
            else {
                panic!("expected a dimension mismatch, got {error:?}");
            };
            assert_eq!(reported_height, Some(expected_height));
            assert_eq!(actual_height, rejected_height);
        }
    }

    #[test]
    fn high_dpi_continuous_media_accepts_an_odd_height() {
        let media = Media::C62;
        let image = DynamicImage::new_rgb8(media.width_dots(), 101);
        let job = PrintJobBuilder::new(media)
            .high_dpi(true)
            .add_label(image)
            .build()
            .unwrap();
        assert_eq!(job.raster_images[0].height(), 101);
    }

    #[test]
    fn two_color_media_requires_standard_dpi() {
        let media = Media::C62R;
        let build = |high_dpi| {
            PrintJobBuilder::new(media)
                .add_label(test_image(media))
                .high_dpi(high_dpi)
                .build()
        };

        assert!(matches!(
            build(true),
            Err(PrintJobCreationError::HighDpiWithTwoColor { media: Media::C62R })
        ));
        assert!(matches!(
            build(false).unwrap().raster_images.as_slice(),
            [RasterImage::TwoColor { .. }]
        ));
    }

    #[test]
    fn dimension_mismatch_error() {
        let wrong_image =
            DynamicImage::ImageRgb8(RgbImage::from_pixel(100, 100, image::Rgb([255, 255, 255])));
        let result = PrintJobBuilder::new(Media::C62)
            .add_label(wrong_image)
            .build();
        assert!(result.is_err());
    }

    #[test]
    fn page_count_with_copies() {
        let job = PrintJobBuilder::new(Media::C62)
            .copies(NonZeroU8::new(3).unwrap())
            .add_label(test_image(Media::C62))
            .add_label(test_image(Media::C62))
            .build()
            .unwrap();

        assert_eq!(job.page_count(), 6); // 3 copies × 2 images
    }

    #[test]
    fn compile_produces_nonempty_output() {
        let job = PrintJobBuilder::new(Media::C62)
            .add_label(test_image(Media::C62))
            .build()
            .unwrap();
        let bytes = job.compile();
        assert!(!bytes.is_empty());
        // Should start with the invalidate command (400 zero bytes)
        assert!(bytes.len() > 400);
        assert!(bytes[..400].iter().all(|&b| b == 0));
    }

    #[test]
    fn into_parts_page_count_matches() {
        let job = PrintJobBuilder::new(Media::C62)
            .copies(NonZeroU8::new(2).unwrap())
            .add_label(test_image(Media::C62))
            .add_label(test_image(Media::C62))
            .build()
            .unwrap();

        let expected_pages = job.page_count();
        let parts = job.into_parts();
        assert_eq!(parts.page_data.len(), expected_pages);
    }
}

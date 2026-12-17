use std::ffi::c_void;
use std::mem::size_of;
use std::ptr;

use windows::core::{w, Result};
use windows::Win32::Foundation::{COLORREF, HWND, POINT, RECT, SIZE};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_FIGURE_BEGIN_FILLED,
    D2D1_FIGURE_BEGIN_HOLLOW, D2D1_FIGURE_END_CLOSED, D2D1_FIGURE_END_OPEN, D2D1_PIXEL_FORMAT,
    D2D_POINT_2F, D2D_RECT_F, D2D_SIZE_U,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1CreateFactory, ID2D1Bitmap, ID2D1DCRenderTarget, ID2D1Factory, ID2D1SolidColorBrush,
    ID2D1StrokeStyle, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, D2D1_BITMAP_PROPERTIES,
    D2D1_CAP_STYLE_ROUND, D2D1_DASH_STYLE_SOLID, D2D1_DRAW_TEXT_OPTIONS_CLIP, D2D1_ELLIPSE,
    D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_FEATURE_LEVEL_DEFAULT, D2D1_LINE_JOIN_ROUND,
    D2D1_QUADRATIC_BEZIER_SEGMENT, D2D1_RENDER_TARGET_PROPERTIES, D2D1_RENDER_TARGET_TYPE_DEFAULT,
    D2D1_RENDER_TARGET_USAGE_NONE, D2D1_ROUNDED_RECT, D2D1_STROKE_STYLE_PROPERTIES,
};
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat, DWRITE_FACTORY_TYPE_SHARED,
    DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT_BOLD,
    DWRITE_FONT_WEIGHT_REGULAR, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_MEASURING_MODE_NATURAL,
    DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING,
    DWRITE_TEXT_ALIGNMENT_TRAILING, DWRITE_WORD_WRAPPING_NO_WRAP,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC, ReleaseDC, SelectObject,
    AC_SRC_ALPHA, AC_SRC_OVER, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, BLENDFUNCTION,
    DIB_RGB_COLORS, HBITMAP, HDC, HGDIOBJ,
};
use windows::Win32::UI::WindowsAndMessaging::{UpdateLayeredWindow, ULW_ALPHA};

use crate::notch::eye_state::{AiNotchState, EyePose};
use crate::notch::media::ArtworkPixels;
use crate::notch::ui::{
    build_buttons, truncate, ButtonIcon, NotchTab, PanelViewData, UiButton, EXPANDED_WIDTH_DIP,
};
use crate::system::volume::VolumeOverlay;

struct DibSurface {
    mem_dc: HDC,
    bitmap: HBITMAP,
    old_obj: HGDIOBJ,
    width: i32,
    height: i32,
}

impl DibSurface {
    fn new(width: i32, height: i32) -> Result<Self> {
        let w = width.max(1);
        let h = height.max(1);
        unsafe {
            let mem_dc = CreateCompatibleDC(None);
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: -h,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };

            let mut bits: *mut c_void = ptr::null_mut();
            let bitmap = CreateDIBSection(mem_dc, &bmi, DIB_RGB_COLORS, &mut bits, None, 0)?;
            let old_obj = SelectObject(mem_dc, bitmap);
            Ok(Self {
                mem_dc,
                bitmap,
                old_obj,
                width: w,
                height: h,
            })
        }
    }
}

impl Drop for DibSurface {
    fn drop(&mut self) {
        unsafe {
            if !self.old_obj.is_invalid() {
                SelectObject(self.mem_dc, self.old_obj);
            }
            if !self.bitmap.is_invalid() {
                let _ = DeleteObject(self.bitmap);
            }
            if !self.mem_dc.is_invalid() {
                let _ = DeleteDC(self.mem_dc);
            }
        }
    }
}

/// Renders both the collapsed eye notch and the borderless monochrome drawer.
pub struct NotchRenderer {
    factory: ID2D1Factory,
    dwrite: IDWriteFactory,
    rt: ID2D1DCRenderTarget,
    round_stroke: ID2D1StrokeStyle,
    notch_brush: ID2D1SolidColorBrush,
    surface_brush: ID2D1SolidColorBrush,
    surface_hover_brush: ID2D1SolidColorBrush,
    accent_brush: ID2D1SolidColorBrush,
    text_brush: ID2D1SolidColorBrush,
    dark_text_brush: ID2D1SolidColorBrush,
    muted_brush: ID2D1SolidColorBrush,
    sclera_brush: ID2D1SolidColorBrush,
    pupil_brush: ID2D1SolidColorBrush,
    catchlight_brush: ID2D1SolidColorBrush,
    cyan_brush: ID2D1SolidColorBrush,
    amber_brush: ID2D1SolidColorBrush,
    surface: Option<DibSurface>,
    cached_art: Option<(u64, ID2D1Bitmap)>,
}

impl NotchRenderer {
    pub fn new() -> Result<Self> {
        unsafe {
            let factory: ID2D1Factory =
                D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let dwrite: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;

            let stroke_props = D2D1_STROKE_STYLE_PROPERTIES {
                startCap: D2D1_CAP_STYLE_ROUND,
                endCap: D2D1_CAP_STYLE_ROUND,
                dashCap: D2D1_CAP_STYLE_ROUND,
                lineJoin: D2D1_LINE_JOIN_ROUND,
                miterLimit: 10.0,
                dashStyle: D2D1_DASH_STYLE_SOLID,
                dashOffset: 0.0,
            };
            let round_stroke = factory.CreateStrokeStyle(&stroke_props, None)?;

            let props = D2D1_RENDER_TARGET_PROPERTIES {
                r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: 96.0,
                dpiY: 96.0,
                usage: D2D1_RENDER_TARGET_USAGE_NONE,
                minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
            };

            let rt = factory.CreateDCRenderTarget(&props)?;

            let make_brush = |r: f32, g: f32, b: f32, a: f32| {
                rt.CreateSolidColorBrush(&D2D1_COLOR_F { r, g, b, a }, None)
            };

            Ok(Self {
                factory,
                dwrite,
                round_stroke,
                notch_brush: make_brush(0.02, 0.02, 0.02, 0.98)?,
                surface_brush: make_brush(0.14, 0.14, 0.14, 1.0)?,
                surface_hover_brush: make_brush(0.22, 0.22, 0.22, 1.0)?,
                accent_brush: make_brush(0.96, 0.96, 0.96, 1.0)?,
                text_brush: make_brush(0.96, 0.96, 0.96, 1.0)?,
                dark_text_brush: make_brush(0.03, 0.03, 0.03, 1.0)?,
                muted_brush: make_brush(0.58, 0.58, 0.58, 1.0)?,
                sclera_brush: make_brush(0.96, 0.96, 0.96, 1.0)?,
                pupil_brush: make_brush(0.03, 0.03, 0.03, 1.0)?,
                catchlight_brush: make_brush(1.0, 1.0, 1.0, 0.94)?,
                cyan_brush: make_brush(0.22, 0.78, 0.98, 1.0)?,
                amber_brush: make_brush(0.96, 0.66, 0.22, 1.0)?,
                rt,
                surface: None,
                cached_art: None,
            })
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn render_and_present(
        &mut self,
        hwnd: HWND,
        origin: POINT,
        width: i32,
        height: i32,
        dpi: u32,
        bottom_radius_dip: f32,
        expand_t: f32,
        pose: EyePose,
        hover_dip: Option<(f32, f32)>,
        anim_secs: f32,
        panel_data: &PanelViewData<'_>,
    ) -> Result<()> {
        let needs_new_surface = match &self.surface {
            Some(s) => s.width != width || s.height != height,
            None => true,
        };
        if needs_new_surface {
            self.surface = Some(DibSurface::new(width, height)?);
        }

        let mem_dc = self.surface.as_ref().expect("surface initialized").mem_dc;
        let scale = (dpi as f32 / 96.0).max(1.0);
        let w = width as f32;
        let h = height as f32;
        let bottom_r = bottom_radius_dip * scale;

        unsafe {
            self.sync_artwork_bitmap(panel_data.media.artwork.as_ref());

            let bind_rect = RECT {
                left: 0,
                top: 0,
                right: width,
                bottom: height,
            };
            self.rt.BindDC(mem_dc, &bind_rect)?;
            self.rt.BeginDraw();
            self.rt.Clear(Some(&D2D1_COLOR_F {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 0.0,
            }));

            // Seamless solid black rounded-bottom shape with no border strokes.
            let body_rect = D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F {
                    left: 0.0,
                    top: -bottom_r,
                    right: w,
                    bottom: h,
                },
                radiusX: bottom_r,
                radiusY: bottom_r,
            };
            self.rt.FillRoundedRectangle(&body_rect, &self.notch_brush);

            let collapsed_alpha = (1.0 - expand_t / 0.35).clamp(0.0, 1.0);
            if collapsed_alpha > 0.01 {
                if let Some(vol) = panel_data.volume_overlay {
                    self.draw_collapsed_volume(w, h, scale, collapsed_alpha, vol)?;
                } else if panel_data.timer_active {
                    self.draw_collapsed_timer(w, h, scale, collapsed_alpha, panel_data)?;
                } else if matches!(panel_data.ai_state, AiNotchState::Thinking) {
                    self.draw_collapsed_ai_thinking(w, h, scale, collapsed_alpha, anim_secs)?;
                } else {
                    self.sclera_brush.SetOpacity(collapsed_alpha);
                    self.pupil_brush.SetOpacity(collapsed_alpha);
                    self.catchlight_brush.SetOpacity(collapsed_alpha);

                    let center_x = w * 0.5;
                    let eye_y = h * 0.48;
                    let eye_spacing = 22.0 * scale;
                    let sclera_rx = 11.5 * scale;
                    let sclera_ry = 12.8 * scale;

                    self.draw_eye(
                        center_x - eye_spacing,
                        eye_y,
                        sclera_rx,
                        sclera_ry,
                        pose.left_open,
                        pose,
                        scale,
                    );
                    self.draw_eye(
                        center_x + eye_spacing,
                        eye_y,
                        sclera_rx,
                        sclera_ry,
                        pose.right_open,
                        pose,
                        scale,
                    );
                    self.draw_collapsed_ai_accent(
                        w,
                        h,
                        scale,
                        collapsed_alpha,
                        anim_secs,
                        panel_data.ai_state,
                    );
                }
            }

            let content_alpha = ((expand_t - 0.35) / 0.65).clamp(0.0, 1.0);
            if content_alpha > 0.01 {
                self.draw_expanded_panel(
                    scale,
                    content_alpha,
                    hover_dip,
                    anim_secs,
                    panel_data,
                )?;
            }

            self.rt.EndDraw(None, None)?;

            let hdc_screen = GetDC(None);
            let pt_src = POINT { x: 0, y: 0 };
            let wnd_size = SIZE {
                cx: width,
                cy: height,
            };
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: 255,
                AlphaFormat: AC_SRC_ALPHA as u8,
            };

            let update_res = UpdateLayeredWindow(
                hwnd,
                hdc_screen,
                Some(&origin),
                Some(&wnd_size),
                mem_dc,
                Some(&pt_src),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            );
            let _ = ReleaseDC(None, hdc_screen);
            update_res?;
        }

        Ok(())
    }

    unsafe fn sync_artwork_bitmap(&mut self, artwork: Option<&ArtworkPixels>) {
        match artwork {
            None => {
                self.cached_art = None;
            }
            Some(art) => {
                if self.cached_art.as_ref().map(|(id, _)| *id) == Some(art.id) {
                    return;
                }
                let props = D2D1_BITMAP_PROPERTIES {
                    pixelFormat: D2D1_PIXEL_FORMAT {
                        format: DXGI_FORMAT_B8G8R8A8_UNORM,
                        alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                    },
                    dpiX: 96.0,
                    dpiY: 96.0,
                };
                self.cached_art = self
                    .rt
                    .CreateBitmap(
                        D2D_SIZE_U {
                            width: art.width,
                            height: art.height,
                        },
                        Some(art.bgra_premultiplied.as_ptr() as *const c_void),
                        art.width * 4,
                        &props,
                    )
                    .ok()
                    .map(|bmp| (art.id, bmp));
            }
        }
    }

    unsafe fn draw_collapsed_volume(
        &self,
        w: f32,
        h: f32,
        scale: f32,
        alpha: f32,
        vol: VolumeOverlay,
    ) -> Result<()> {
        self.surface_brush.SetOpacity(alpha);
        self.accent_brush.SetOpacity(alpha);
        self.text_brush.SetOpacity(alpha);
        self.muted_brush.SetOpacity(alpha);

        let left_fmt = self.create_text_format(
            10.5 * scale,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        )?;
        let right_fmt = self.create_text_format(
            11.0 * scale,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            DWRITE_TEXT_ALIGNMENT_TRAILING,
        )?;

        let label = if vol.muted { "MUTE" } else { "VOL" };
        let pct_text = if vol.muted {
            "0%".to_string()
        } else {
            format!("{}%", vol.percent)
        };
        let cy = h * 0.5;

        self.draw_text(
            label,
            &left_fmt,
            (20.0 * scale, 2.0 * scale, 56.0 * scale, h - 2.0 * scale),
            if vol.muted {
                &self.muted_brush
            } else {
                &self.text_brush
            },
        );
        self.draw_progress_bar(
            58.0 * scale,
            cy - 2.2 * scale,
            (w - 116.0 * scale).max(10.0),
            4.4 * scale,
            if vol.muted {
                0.0
            } else {
                vol.percent as f32 / 100.0
            },
        );
        self.draw_text(
            &pct_text,
            &right_fmt,
            (w - 56.0 * scale, 2.0 * scale, w - 20.0 * scale, h - 2.0 * scale),
            if vol.muted {
                &self.muted_brush
            } else {
                &self.text_brush
            },
        );

        Ok(())
    }

    unsafe fn draw_collapsed_timer(
        &self,
        w: f32,
        h: f32,
        scale: f32,
        alpha: f32,
        data: &PanelViewData<'_>,
    ) -> Result<()> {
        self.surface_brush.SetOpacity(alpha);
        self.accent_brush.SetOpacity(alpha);
        self.text_brush.SetOpacity(alpha);
        self.muted_brush.SetOpacity(alpha);

        let time_fmt = self.create_text_format(
            14.0 * scale,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            DWRITE_TEXT_ALIGNMENT_CENTER,
        )?;
        let tag_fmt = self.create_text_format(
            9.5 * scale,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            DWRITE_TEXT_ALIGNMENT_TRAILING,
        )?;

        let cy = (h - 4.0 * scale) * 0.5;
        let left_x = 30.0 * scale;
        if data.timer_running {
            let dot = D2D1_ELLIPSE {
                point: D2D_POINT_2F { x: left_x, y: cy },
                radiusX: 3.0 * scale,
                radiusY: 3.0 * scale,
            };
            self.rt.FillEllipse(&dot, &self.text_brush);
        } else {
            let bar_w = 2.2 * scale;
            let bar_h = 8.0 * scale;
            let gap = 2.2 * scale;
            let b1 = D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F {
                    left: left_x - gap * 0.5 - bar_w,
                    top: cy - bar_h * 0.5,
                    right: left_x - gap * 0.5,
                    bottom: cy + bar_h * 0.5,
                },
                radiusX: 1.0 * scale,
                radiusY: 1.0 * scale,
            };
            let b2 = D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F {
                    left: left_x + gap * 0.5,
                    top: cy - bar_h * 0.5,
                    right: left_x + gap * 0.5 + bar_w,
                    bottom: cy + bar_h * 0.5,
                },
                radiusX: 1.0 * scale,
                radiusY: 1.0 * scale,
            };
            self.rt.FillRoundedRectangle(&b1, &self.muted_brush);
            self.rt.FillRoundedRectangle(&b2, &self.muted_brush);
        }

        let time_brush = if data.timer_running {
            &self.text_brush
        } else {
            &self.muted_brush
        };
        self.draw_text(
            data.timer_text,
            &time_fmt,
            (28.0 * scale, 1.0 * scale, w - 28.0 * scale, h - 5.0 * scale),
            time_brush,
        );

        let tag = if !data.timer_running && data.timer_text == "00:00" {
            "DONE"
        } else {
            data.timer_mode.label()
        };
        self.draw_text(
            tag,
            &tag_fmt,
            (w - 64.0 * scale, 1.0 * scale, w - 20.0 * scale, h - 5.0 * scale),
            &self.muted_brush,
        );

        self.draw_progress_bar(
            24.0 * scale,
            h - 5.2 * scale,
            (w - 48.0 * scale).max(1.0),
            2.2 * scale,
            data.timer_progress,
        );

        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    unsafe fn draw_expanded_panel(
        &self,
        scale: f32,
        content_alpha: f32,
        hover_dip: Option<(f32, f32)>,
        anim_secs: f32,
        data: &PanelViewData<'_>,
    ) -> Result<()> {
        self.surface_brush.SetOpacity(content_alpha);
        self.surface_hover_brush.SetOpacity(content_alpha);
        self.accent_brush.SetOpacity(content_alpha);
        self.text_brush.SetOpacity(content_alpha);
        self.dark_text_brush.SetOpacity(content_alpha);
        self.muted_brush.SetOpacity(content_alpha);

        let title_fmt = self.create_text_format(
            12.0 * scale,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        )?;
        let clock_fmt = self.create_text_format(
            11.0 * scale,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        )?;
        let body_fmt = self.create_text_format(
            10.5 * scale,
            DWRITE_FONT_WEIGHT_REGULAR,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        )?;
        let center_fmt = self.create_text_format(
            10.0 * scale,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            DWRITE_TEXT_ALIGNMENT_CENTER,
        )?;
        let right_fmt = self.create_text_format(
            10.5 * scale,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            DWRITE_TEXT_ALIGNMENT_TRAILING,
        )?;
        let timer_fmt = self.create_text_format(
            26.0 * scale,
            DWRITE_FONT_WEIGHT_BOLD,
            DWRITE_TEXT_ALIGNMENT_CENTER,
        )?;

        // Borderless header: 12h clock on left, centered tabs, battery on right.
        self.draw_text(
            data.clock_text,
            &clock_fmt,
            (18.0 * scale, 8.0 * scale, 96.0 * scale, 28.0 * scale),
            &self.text_brush,
        );

        self.draw_text(
            data.battery_text,
            &right_fmt,
            (
                274.0 * scale,
                8.0 * scale,
                (EXPANDED_WIDTH_DIP - 18.0) * scale,
                28.0 * scale,
            ),
            &self.muted_brush,
        );

        match data.tab {
            NotchTab::Media => {
                if let Some((_, bmp)) = &self.cached_art {
                    let dest = D2D_RECT_F {
                        left: 18.0 * scale,
                        top: 39.0 * scale,
                        right: 54.0 * scale,
                        bottom: 75.0 * scale,
                    };
                    self.rt.DrawBitmap(
                        bmp,
                        Some(&dest),
                        content_alpha,
                        D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                        None,
                    );
                } else {
                    // Fallback floating monochrome sound bars when no thumbnail is available.
                    for i in 0..4 {
                        let bar_h = if data.media.playing {
                            8.0 + ((anim_secs * 6.5 + i as f32 * 1.3).sin() * 0.5 + 0.5) * 18.0
                        } else {
                            7.0
                        };
                        let bx = (20.0 + i as f32 * 7.5) * scale;
                        let bar = D2D1_ROUNDED_RECT {
                            rect: D2D_RECT_F {
                                left: bx,
                                top: (74.0 - bar_h) * scale,
                                right: bx + 4.0 * scale,
                                bottom: 74.0 * scale,
                            },
                            radiusX: 2.0 * scale,
                            radiusY: 2.0 * scale,
                        };
                        let brush = if data.media.playing {
                            &self.text_brush
                        } else {
                            &self.muted_brush
                        };
                        self.rt.FillRoundedRectangle(&bar, brush);
                    }
                }

                let title_str = if data.media.has_session && !data.media.title.is_empty() {
                    truncate(&data.media.title, 30)
                } else {
                    "No media playing".to_string()
                };
                let artist_str = if data.media.has_session && !data.media.artist.is_empty() {
                    truncate(&data.media.artist, 34)
                } else {
                    "Play audio in Spotify, browser, or VLC".to_string()
                };

                self.draw_text(
                    &title_str,
                    &title_fmt,
                    (58.0 * scale, 40.0 * scale, 326.0 * scale, 58.0 * scale),
                    &self.text_brush,
                );
                self.draw_text(
                    &artist_str,
                    &body_fmt,
                    (58.0 * scale, 59.0 * scale, 326.0 * scale, 76.0 * scale),
                    &self.muted_brush,
                );

                let progress = if data.media.duration_secs > 0 {
                    (data.media.position_secs as f32 / data.media.duration_secs as f32)
                        .clamp(0.0, 1.0)
                } else {
                    0.0
                };
                self.draw_progress_bar(
                    18.0 * scale,
                    89.0 * scale,
                    248.0 * scale,
                    3.5 * scale,
                    progress,
                );

                let time_label = if data.media.duration_secs > 0 {
                    format!(
                        "{}:{:02}/{}:{:02}",
                        data.media.position_secs / 60,
                        data.media.position_secs % 60,
                        data.media.duration_secs / 60,
                        data.media.duration_secs % 60
                    )
                } else {
                    "--:--".to_string()
                };
                self.draw_text(
                    &time_label,
                    &right_fmt,
                    (268.0 * scale, 82.0 * scale, 326.0 * scale, 98.0 * scale),
                    &self.muted_brush,
                );
            }
            NotchTab::Timer => {
                self.draw_text(
                    data.timer_text,
                    &timer_fmt,
                    (24.0 * scale, 64.0 * scale, 320.0 * scale, 96.0 * scale),
                    &self.text_brush,
                );
                self.draw_progress_bar(
                    68.0 * scale,
                    100.0 * scale,
                    208.0 * scale,
                    4.0 * scale,
                    data.timer_progress,
                );
            }
            NotchTab::Ai => {
                self.draw_text(
                    "Neo Voice Assistant",
                    &title_fmt,
                    (24.0 * scale, 50.0 * scale, 320.0 * scale, 72.0 * scale),
                    &self.text_brush,
                );
                self.draw_text(
                    data.ai_status,
                    &title_fmt,
                    (24.0 * scale, 74.0 * scale, 320.0 * scale, 98.0 * scale),
                    &self.muted_brush,
                );
            }
        }

        let buttons = build_buttons(data);
        for btn in &buttons {
            let hovered = hover_dip
                .map(|(hx, hy)| {
                    hx >= btn.rect.0 && hx <= btn.rect.2 && hy >= btn.rect.1 && hy <= btn.rect.3
                })
                .unwrap_or(false);
            self.draw_button(btn, hovered, scale, &center_fmt);
        }

        Ok(())
    }

    unsafe fn draw_button(
        &self,
        btn: &UiButton,
        hovered: bool,
        scale: f32,
        fmt: &IDWriteTextFormat,
    ) {
        let (l, t, r, b) = btn.rect;
        let rect = D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F {
                left: l * scale,
                top: t * scale,
                right: r * scale,
                bottom: b * scale,
            },
            radiusX: btn.radius * scale,
            radiusY: btn.radius * scale,
        };

        let is_white_pill = btn.accent;
        let fill: Option<&ID2D1SolidColorBrush> = if is_white_pill {
            Some(&self.accent_brush)
        } else if btn.active {
            Some(&self.surface_hover_brush)
        } else if hovered {
            Some(&self.surface_brush)
        } else if !btn.borderless {
            Some(&self.surface_brush)
        } else {
            None
        };

        if let Some(bg) = fill {
            self.rt.FillRoundedRectangle(&rect, bg);
        }

        let fg = if is_white_pill {
            &self.dark_text_brush
        } else if btn.active || hovered || !btn.borderless {
            &self.text_brush
        } else {
            &self.muted_brush
        };

        if btn.icon != ButtonIcon::None {
            let cx = (l + r) * 0.5 * scale;
            let cy = (t + b) * 0.5 * scale;
            let _ = self.draw_button_icon(btn.icon, cx, cy, scale, fg);
        } else {
            self.draw_text(&btn.label, fmt, rect_tuple_scaled(btn.rect, scale), fg);
        }
    }

    unsafe fn draw_button_icon(
        &self,
        icon: ButtonIcon,
        cx: f32,
        cy: f32,
        scale: f32,
        brush: &ID2D1SolidColorBrush,
    ) -> Result<()> {
        match icon {
            ButtonIcon::Play => {
                let half_h = 6.0 * scale;
                let left = cx - 3.6 * scale;
                let right = cx + 6.0 * scale;
                self.fill_triangle(
                    D2D_POINT_2F {
                        x: left,
                        y: cy - half_h,
                    },
                    D2D_POINT_2F {
                        x: left,
                        y: cy + half_h,
                    },
                    D2D_POINT_2F { x: right, y: cy },
                    brush,
                )?;
            }
            ButtonIcon::Pause => {
                let bar_w = 3.0 * scale;
                let bar_h = 11.0 * scale;
                let gap = 2.6 * scale;
                let left_bar = D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F {
                        left: cx - gap * 0.5 - bar_w,
                        top: cy - bar_h * 0.5,
                        right: cx - gap * 0.5,
                        bottom: cy + bar_h * 0.5,
                    },
                    radiusX: 1.0 * scale,
                    radiusY: 1.0 * scale,
                };
                let right_bar = D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F {
                        left: cx + gap * 0.5,
                        top: cy - bar_h * 0.5,
                        right: cx + gap * 0.5 + bar_w,
                        bottom: cy + bar_h * 0.5,
                    },
                    radiusX: 1.0 * scale,
                    radiusY: 1.0 * scale,
                };
                self.rt.FillRoundedRectangle(&left_bar, brush);
                self.rt.FillRoundedRectangle(&right_bar, brush);
            }
            ButtonIcon::Prev => {
                let bar_w = 2.0 * scale;
                let half_h = 5.0 * scale;
                let bar = D2D_RECT_F {
                    left: cx - 6.0 * scale,
                    top: cy - half_h,
                    right: cx - 6.0 * scale + bar_w,
                    bottom: cy + half_h,
                };
                self.rt.FillRectangle(&bar, brush);
                self.fill_triangle(
                    D2D_POINT_2F {
                        x: cx + 5.5 * scale,
                        y: cy - half_h,
                    },
                    D2D_POINT_2F {
                        x: cx + 5.5 * scale,
                        y: cy + half_h,
                    },
                    D2D_POINT_2F {
                        x: cx - 3.0 * scale,
                        y: cy,
                    },
                    brush,
                )?;
            }
            ButtonIcon::Next => {
                let bar_w = 2.0 * scale;
                let half_h = 5.0 * scale;
                self.fill_triangle(
                    D2D_POINT_2F {
                        x: cx - 5.5 * scale,
                        y: cy - half_h,
                    },
                    D2D_POINT_2F {
                        x: cx - 5.5 * scale,
                        y: cy + half_h,
                    },
                    D2D_POINT_2F {
                        x: cx + 3.0 * scale,
                        y: cy,
                    },
                    brush,
                )?;
                let bar = D2D_RECT_F {
                    left: cx + 6.0 * scale - bar_w,
                    top: cy - half_h,
                    right: cx + 6.0 * scale,
                    bottom: cy + half_h,
                };
                self.rt.FillRectangle(&bar, brush);
            }
            ButtonIcon::None => {}
        }
        Ok(())
    }

    unsafe fn fill_triangle(
        &self,
        p0: D2D_POINT_2F,
        p1: D2D_POINT_2F,
        p2: D2D_POINT_2F,
        brush: &ID2D1SolidColorBrush,
    ) -> Result<()> {
        let geom = self.factory.CreatePathGeometry()?;
        let sink = geom.Open()?;
        sink.BeginFigure(p0, D2D1_FIGURE_BEGIN_FILLED);
        sink.AddLine(p1);
        sink.AddLine(p2);
        sink.EndFigure(D2D1_FIGURE_END_CLOSED);
        sink.Close()?;
        self.rt.FillGeometry(&geom, brush, None);
        Ok(())
    }

    unsafe fn draw_progress_bar(&self, x: f32, y: f32, w: f32, h: f32, progress: f32) {
        let r = h * 0.5;
        let bg = D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F {
                left: x,
                top: y,
                right: x + w,
                bottom: y + h,
            },
            radiusX: r,
            radiusY: r,
        };
        self.rt.FillRoundedRectangle(&bg, &self.surface_brush);

        let fill_w = (w * progress.clamp(0.0, 1.0)).max(0.0);
        if fill_w > 1.0 {
            let fg = D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F {
                    left: x,
                    top: y,
                    right: x + fill_w,
                    bottom: y + h,
                },
                radiusX: r,
                radiusY: r,
            };
            self.rt.FillRoundedRectangle(&fg, &self.accent_brush);
        }
    }

    unsafe fn create_text_format(
        &self,
        size: f32,
        weight: windows::Win32::Graphics::DirectWrite::DWRITE_FONT_WEIGHT,
        align: windows::Win32::Graphics::DirectWrite::DWRITE_TEXT_ALIGNMENT,
    ) -> Result<IDWriteTextFormat> {
        let fmt = self.dwrite.CreateTextFormat(
            w!("Segoe UI"),
            None,
            weight,
            DWRITE_FONT_STYLE_NORMAL,
            DWRITE_FONT_STRETCH_NORMAL,
            size,
            w!("en-US"),
        )?;
        fmt.SetTextAlignment(align)?;
        fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
        fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
        Ok(fmt)
    }

    unsafe fn draw_text(
        &self,
        text: &str,
        fmt: &IDWriteTextFormat,
        bounds: (f32, f32, f32, f32),
        brush: &ID2D1SolidColorBrush,
    ) {
        let wide: Vec<u16> = text.encode_utf16().collect();
        let rect = D2D_RECT_F {
            left: bounds.0,
            top: bounds.1,
            right: bounds.2,
            bottom: bounds.3,
        };
        self.rt.DrawText(
            &wide,
            fmt,
            &rect,
            brush,
            D2D1_DRAW_TEXT_OPTIONS_CLIP,
            DWRITE_MEASURING_MODE_NATURAL,
        );
    }

    #[allow(clippy::too_many_arguments)]
    unsafe fn draw_eye(
        &self,
        cx: f32,
        cy: f32,
        rx: f32,
        ry: f32,
        openness: f32,
        pose: EyePose,
        scale: f32,
    ) {
        if pose.happy_amount > 0.55 {
            let _ = self.draw_happy_arch(cx, cy, rx * 0.85, ry * 0.55, scale);
            return;
        }

        let open = openness.clamp(0.06, 1.18);
        let effective_ry = (ry * open).max(1.5 * scale);

        let sclera = D2D1_ELLIPSE {
            point: D2D_POINT_2F { x: cx, y: cy },
            radiusX: rx,
            radiusY: effective_ry,
        };
        self.rt.FillEllipse(&sclera, &self.sclera_brush);

        if open < 0.28 {
            return;
        }

        let pupil_rx = 5.2 * scale * pose.pupil_scale;
        let pupil_ry =
            (5.6 * scale * pose.pupil_scale * (1.0 - 0.30 * pose.squint_amount))
                .min(effective_ry * 0.84);
        let max_offset_x = (rx - pupil_rx - 1.5 * scale).max(0.0);
        let max_offset_y = (effective_ry - pupil_ry - 1.0 * scale).max(0.0);

        let px = cx + pose.look_x * max_offset_x;
        let py = cy + pose.look_y * max_offset_y;

        let pupil = D2D1_ELLIPSE {
            point: D2D_POINT_2F { x: px, y: py },
            radiusX: pupil_rx,
            radiusY: pupil_ry,
        };
        self.rt.FillEllipse(&pupil, &self.pupil_brush);

        let catchlight_r = 1.45 * scale * pose.pupil_scale;
        let highlight = D2D1_ELLIPSE {
            point: D2D_POINT_2F {
                x: px - 1.5 * scale,
                y: py - 1.6 * scale,
            },
            radiusX: catchlight_r,
            radiusY: catchlight_r,
        };
        self.rt.FillEllipse(&highlight, &self.catchlight_brush);
    }

    unsafe fn draw_happy_arch(
        &self,
        cx: f32,
        cy: f32,
        half_w: f32,
        arch_h: f32,
        scale: f32,
    ) -> Result<()> {
        let geom = self.factory.CreatePathGeometry()?;
        let sink = geom.Open()?;
        let base_y = cy + arch_h * 0.45;
        sink.BeginFigure(
            D2D_POINT_2F {
                x: cx - half_w,
                y: base_y,
            },
            D2D1_FIGURE_BEGIN_HOLLOW,
        );
        sink.AddQuadraticBezier(&D2D1_QUADRATIC_BEZIER_SEGMENT {
            point1: D2D_POINT_2F {
                x: cx,
                y: base_y - arch_h * 2.0,
            },
            point2: D2D_POINT_2F {
                x: cx + half_w,
                y: base_y,
            },
        });
        sink.EndFigure(D2D1_FIGURE_END_OPEN);
        sink.Close()?;
        self.rt
            .DrawGeometry(&geom, &self.sclera_brush, 3.2 * scale, &self.round_stroke);
        Ok(())
    }

    unsafe fn draw_collapsed_ai_thinking(
        &self,
        w: f32,
        h: f32,
        scale: f32,
        alpha: f32,
        anim_secs: f32,
    ) -> Result<()> {
        let cx = w * 0.5;
        let cy = h * 0.50;
        let spacing = 14.0 * scale;
        for i in 0..3 {
            let phase = anim_secs * 5.0 - (i as f32) * 0.9;
            let pulse = (phase.sin() * 0.5 + 0.5).clamp(0.0, 1.0);
            let r = (2.8 + pulse * 2.0) * scale;
            self.cyan_brush.SetOpacity(alpha * (0.35 + pulse * 0.65));
            let dot = D2D1_ELLIPSE {
                point: D2D_POINT_2F {
                    x: cx + ((i as f32) - 1.0) * spacing,
                    y: cy - pulse * 1.5 * scale,
                },
                radiusX: r,
                radiusY: r,
            };
            self.rt.FillEllipse(&dot, &self.cyan_brush);
        }
        Ok(())
    }

    unsafe fn draw_collapsed_ai_accent(
        &self,
        w: f32,
        h: f32,
        scale: f32,
        alpha: f32,
        anim_secs: f32,
        state: AiNotchState,
    ) {
        match state {
            AiNotchState::Listening { level } => {
                self.cyan_brush.SetOpacity(alpha * 0.92);
                let cy = h * 0.5;
                let norm_lvl = level.clamp(0.08, 1.0);
                let bar_w = 2.4 * scale;
                let offsets = [-56.0_f32, -49.0, 49.0, 56.0];
                for (idx, off_x) in offsets.iter().enumerate() {
                    let wave = ((anim_secs * 9.0 + idx as f32 * 1.3).sin() * 0.5 + 0.5) * norm_lvl;
                    let half_h = (3.0 + wave * 7.5) * scale;
                    let x = w * 0.5 + (*off_x) * scale;
                    let rr = D2D1_ROUNDED_RECT {
                        rect: D2D_RECT_F {
                            left: x - bar_w * 0.5,
                            top: cy - half_h,
                            right: x + bar_w * 0.5,
                            bottom: cy + half_h,
                        },
                        radiusX: bar_w * 0.5,
                        radiusY: bar_w * 0.5,
                    };
                    self.rt.FillRoundedRectangle(&rr, &self.cyan_brush);
                }
            }
            AiNotchState::Armed => {
                self.cyan_brush.SetOpacity(alpha * 0.85);
                let dot = D2D1_ELLIPSE {
                    point: D2D_POINT_2F {
                        x: w * 0.5 + 52.0 * scale,
                        y: h * 0.5,
                    },
                    radiusX: 2.8 * scale,
                    radiusY: 2.8 * scale,
                };
                self.rt.FillEllipse(&dot, &self.cyan_brush);
            }
            AiNotchState::WaitingConfirm => {
                self.amber_brush.SetOpacity(alpha * 0.95);
                let dot = D2D1_ELLIPSE {
                    point: D2D_POINT_2F {
                        x: w * 0.5 + 52.0 * scale,
                        y: h * 0.5,
                    },
                    radiusX: 3.4 * scale,
                    radiusY: 3.4 * scale,
                };
                self.rt.FillEllipse(&dot, &self.amber_brush);
            }
            AiNotchState::Idle | AiNotchState::Acting | AiNotchState::Speaking | AiNotchState::Thinking => {}
        }
    }
}

fn rect_tuple_scaled(r: (f32, f32, f32, f32), scale: f32) -> (f32, f32, f32, f32) {
    (r.0 * scale, r.1 * scale, r.2 * scale, r.3 * scale)
}

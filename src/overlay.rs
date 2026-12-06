use crate::config::OverlayStyle;
use crate::image_ops::{CapturedOutput, LogicalRect};
use anyhow::{Context, Result};
use memmap2::MmapMut;
use std::fs::File;
use std::sync::Arc;
use std::os::fd::AsFd;
use wayland_client::protocol::{
    wl_buffer, wl_callback, wl_compositor, wl_keyboard, wl_output, wl_pointer, wl_registry,
    wl_seat, wl_shm, wl_shm_pool, wl_surface,
};
use wayland_client::{Connection, Dispatch, QueueHandle, WEnum, delegate_noop};
use wayland_cursor::CursorTheme;
use wayland_protocols::wp::cursor_shape::v1::client::{
    wp_cursor_shape_device_v1, wp_cursor_shape_manager_v1,
};
use wayland_protocols::wp::viewporter::client::{wp_viewport, wp_viewporter};
use wayland_protocols_wlr::layer_shell::v1::client::{zwlr_layer_shell_v1, zwlr_layer_surface_v1};

const BTN_LEFT: u32 = 0x110;
const BTN_RIGHT: u32 = 0x111;
const KEY_ESC: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectionResult {
    Selected(LogicalRect),
    Cancelled,
}

struct SurfaceOverlay {
    output_idx: usize,
    surface: wl_surface::WlSurface,
    layer_surface: zwlr_layer_surface_v1::ZwlrLayerSurfaceV1,
    viewport: Option<wp_viewport::WpViewport>,
    configured: bool,
    frame_pending: bool,
    last_drawn_px: Option<(usize, usize, usize, usize)>,
    _file: File,
    mmap: MmapMut,
    _pool: wl_shm_pool::WlShmPool,
    buffer: wl_buffer::WlBuffer,
}

struct WaylandOutputBinding {
    wl_output: wl_output::WlOutput,
    name: String,
    x: i32,
    y: i32,
}

struct OverlayState {
    captured: Arc<Vec<CapturedOutput>>,
    style: OverlayStyle,
    compositor: Option<wl_compositor::WlCompositor>,
    shm: Option<wl_shm::WlShm>,
    layer_shell: Option<zwlr_layer_shell_v1::ZwlrLayerShellV1>,
    viewporter: Option<wp_viewporter::WpViewporter>,
    cursor_shape_mgr: Option<wp_cursor_shape_manager_v1::WpCursorShapeManagerV1>,
    seat: Option<wl_seat::WlSeat>,
    pointer: Option<wl_pointer::WlPointer>,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    cursor_shape_dev: Option<wp_cursor_shape_device_v1::WpCursorShapeDeviceV1>,
    cursor_surface: Option<wl_surface::WlSurface>,
    cursor_theme: Option<CursorTheme>,
    wl_outputs: Vec<WaylandOutputBinding>,
    overlays: Vec<SurfaceOverlay>,

    active_overlay_idx: Option<usize>,
    pointer_gx: f64,
    pointer_gy: f64,
    is_selecting: bool,
    start_x: f64,
    start_y: f64,
    end_x: f64,
    end_y: f64,
    needs_redraw: bool,
    result: Option<SelectionResult>,
}

impl OverlayState {
    fn new(captured: Arc<Vec<CapturedOutput>>, style: OverlayStyle) -> Self {
        Self {
            captured,
            style,
            compositor: None,
            shm: None,
            layer_shell: None,
            viewporter: None,
            cursor_shape_mgr: None,
            seat: None,
            pointer: None,
            keyboard: None,
            cursor_shape_dev: None,
            cursor_surface: None,
            cursor_theme: None,
            wl_outputs: Vec::new(),
            overlays: Vec::new(),
            active_overlay_idx: None,
            pointer_gx: 0.0,
            pointer_gy: 0.0,
            is_selecting: false,
            start_x: 0.0,
            start_y: 0.0,
            end_x: 0.0,
            end_y: 0.0,
            needs_redraw: false,
            result: None,
        }
    }

    fn current_selection(&self) -> Option<LogicalRect> {
        if !self.is_selecting {
            return None;
        }
        Some(LogicalRect::from_points(
            self.start_x,
            self.start_y,
            self.end_x,
            self.end_y,
        ))
    }

    fn redraw_all(&mut self, qh: &QueueHandle<Self>) {
        let sel = self.current_selection();
        let mut any_deferred = false;
        for (overlay_idx, overlay) in self.overlays.iter_mut().enumerate() {
            if !overlay.configured {
                continue;
            }
            if overlay.frame_pending {
                any_deferred = true;
                continue;
            }
            let out = &self.captured[overlay.output_idx];
            if let Some((new_px, (dx1, dy1, dx2, dy2))) = update_overlay_dirty(
                out,
                &mut overlay.mmap,
                overlay.last_drawn_px,
                sel,
                &self.style,
            ) {
                overlay.last_drawn_px = new_px;
                overlay.frame_pending = true;
                overlay.surface.frame(qh, overlay_idx);
                overlay.surface.attach(Some(&overlay.buffer), 0, 0);
                overlay.surface.damage_buffer(
                    dx1 as i32,
                    dy1 as i32,
                    (dx2 - dx1) as i32,
                    (dy2 - dy1) as i32,
                );
                overlay.surface.commit();
            }
        }
        self.needs_redraw = any_deferred;
    }
}

fn shm_format_for(pf: crate::image_ops::PixelFormat) -> wl_shm::Format {
    match pf {
        crate::image_ops::PixelFormat::Argb8888 => wl_shm::Format::Argb8888,
        crate::image_ops::PixelFormat::Xrgb8888 => wl_shm::Format::Xrgb8888,
        crate::image_ops::PixelFormat::Abgr8888 => wl_shm::Format::Abgr8888,
        crate::image_ops::PixelFormat::Xbgr8888 => wl_shm::Format::Xbgr8888,
    }
}

fn selection_pixel_bounds(
    out: &CapturedOutput,
    selection: Option<LogicalRect>,
) -> Option<(usize, usize, usize, usize)> {
    let rect = selection?;
    if rect.width <= 0 || rect.height <= 0 {
        return None;
    }

    let ox1 = out.logical_x;
    let oy1 = out.logical_y;
    let ox2 = ox1 + out.logical_width;
    let oy2 = oy1 + out.logical_height;

    let ix1 = rect.x.max(ox1);
    let iy1 = rect.y.max(oy1);
    let ix2 = (rect.x + rect.width).min(ox2);
    let iy2 = (rect.y + rect.height).min(oy2);

    if ix1 >= ix2 || iy1 >= iy2 {
        return None;
    }

    let sx = out.scale_x();
    let sy = out.scale_y();
    let px_x1 = (((ix1 - ox1) as f64 * sx).floor() as i32).clamp(0, out.width as i32) as usize;
    let px_y1 = (((iy1 - oy1) as f64 * sy).floor() as i32).clamp(0, out.height as i32) as usize;
    let px_x2 = (((ix2 - ox1) as f64 * sx).ceil() as i32).clamp(0, out.width as i32) as usize;
    let px_y2 = (((iy2 - oy1) as f64 * sy).ceil() as i32).clamp(0, out.height as i32) as usize;

    if px_x1 >= px_x2 || px_y1 >= px_y2 {
        return None;
    }

    Some((px_x1, px_y1, px_x2, px_y2))
}

#[inline(always)]
fn blend_px(bg: [u8; 4], fg: [u8; 4], alpha: f32) -> [u8; 4] {
    let inv = 1.0 - alpha;
    [
        (bg[0] as f32 * inv + fg[0] as f32 * alpha).round() as u8,
        (bg[1] as f32 * inv + fg[1] as f32 * alpha).round() as u8,
        (bg[2] as f32 * inv + fg[2] as f32 * alpha).round() as u8,
        255,
    ]
}

#[inline(always)]
fn rounded_box_sdf(px: f32, py: f32, mid_x: f32, mid_y: f32, hw: f32, hh: f32, r: f32) -> f32 {
    let dx = (px - mid_x).abs() - (hw - r);
    let dy = (py - mid_y).abs() - (hh - r);
    dx.max(0.0).hypot(dy.max(0.0)) + dx.max(dy).min(0.0) - r
}

#[inline(always)]
fn glow_falloff(dist: f32, glow_radius: f32, max_alpha: f32) -> f32 {
    if glow_radius <= 0.0 || max_alpha <= 0.0 || dist >= glow_radius {
        return 0.0;
    }
    let t = (1.0 - dist.max(0.0) / glow_radius).clamp(0.0, 1.0);
    t * t * (0.4 + 0.6 * t) * max_alpha
}

#[inline(always)]
fn read_px(bytes: &[u8], off: usize) -> [u8; 4] {
    [bytes[off], bytes[off + 1], bytes[off + 2], bytes[off + 3]]
}

/// Incrementally update only the dirty region between `prev_px` and `selection`.
/// Renders mild corner rounding, a 2px border, and a soft outer glow using `style`.
/// Returns `Some((new_drawn_px, (dirty_x1, dirty_y1, dirty_x2, dirty_y2)))` if anything changed.
#[allow(clippy::type_complexity)]
fn update_overlay_dirty(
    out: &CapturedOutput,
    mmap: &mut MmapMut,
    prev_px: Option<(usize, usize, usize, usize)>,
    selection: Option<LogicalRect>,
    style: &OverlayStyle,
) -> Option<(Option<(usize, usize, usize, usize)>, (usize, usize, usize, usize))> {
    let curr_px = selection_pixel_bounds(out, selection);
    let glow_radius = style.glow_radius.max(0.0);
    let glow_pad = glow_radius.ceil() as usize;
    let drawn_px = curr_px.map(|(cx1, cy1, cx2, cy2)| {
        (
            cx1.saturating_sub(glow_pad),
            cy1.saturating_sub(glow_pad),
            (cx2 + glow_pad).min(out.width as usize),
            (cy2 + glow_pad).min(out.height as usize),
        )
    });

    if drawn_px == prev_px {
        return None;
    }

    let stride = out.stride as usize;

    // 1. Restore previous selection + glow area back to frozen grayscale
    if let Some((px1, py1, px2, py2)) = prev_px {
        let row_bytes = (px2 - px1) * 4;
        for y in py1..py2 {
            let off = y * stride + px1 * 4;
            mmap[off..off + row_bytes].copy_from_slice(&out.gray_bytes[off..off + row_bytes]);
        }
    }

    // 2. Reveal new selection area in original color with rounded corners, 2px border, and outer glow
    if let (Some((cx1, cy1, cx2, cy2)), Some((gx1, gy1, gx2, gy2))) = (curr_px, drawn_px) {
        let w = (cx2 - cx1) as f32;
        let h = (cy2 - cy1) as f32;
        let hw = w * 0.5;
        let hh = h * 0.5;
        let mid_x = cx1 as f32 + hw;
        let mid_y = cy1 as f32 + hh;
        let r = style.corner_radius.min(hw).min(hh);
        let bw = style.border_width;
        let border_alpha = style.border_rgba[3] as f32 / 255.0;
        let max_glow_alpha = style.glow_intensity.clamp(0.0, 1.0) * border_alpha;
        let border_native = out.format.from_rgba(style.border_rgba);

        let r_ceil = (r.ceil() as usize + 1).min((cy2 - cy1) / 2);
        let mid_y1 = cy1 + r_ceil;
        let mid_y2 = cy2 - r_ceil;
        let bw_px = (bw.round() as usize).max(1);

        // Helper to render a single row with anti-aliased rounded SDF + outer glow
        let render_sdf_row = |mmap: &mut MmapMut, y: usize| {
            let py = y as f32 + 0.5;
            for x in gx1..gx2 {
                let px = x as f32 + 0.5;
                let dist = rounded_box_sdf(px, py, mid_x, mid_y, hw, hh, r);
                if dist >= glow_radius && dist >= 0.5 {
                    continue; // outside glow and selection, keep frozen grayscale
                }
                let off = y * stride + x * 4;
                let gray_px = read_px(&out.gray_bytes, off);

                if dist >= 0.5 {
                    let g_alpha = glow_falloff(dist, glow_radius, max_glow_alpha);
                    if g_alpha > 0.001 {
                        let glow_px = blend_px(gray_px, border_native, g_alpha);
                        mmap[off..off + 4].copy_from_slice(&glow_px);
                    }
                    continue;
                }

                let inside_cov = (0.5 - dist).clamp(0.0, 1.0);
                let inner_cov = (0.5 - (dist + bw)).clamp(0.0, 1.0);
                let b_cov = (inside_cov - inner_cov).clamp(0.0, 1.0) * border_alpha;

                let color_px = read_px(&out.color_bytes, off);
                let bg = if dist > -0.5 {
                    let g_alpha = glow_falloff(dist, glow_radius, max_glow_alpha);
                    if g_alpha > 0.001 {
                        blend_px(gray_px, border_native, g_alpha)
                    } else {
                        gray_px
                    }
                } else {
                    gray_px
                };

                let base = if inside_cov >= 0.999 {
                    color_px
                } else {
                    blend_px(bg, color_px, inside_cov)
                };

                let final_px = if b_cov <= 0.001 {
                    base
                } else if b_cov >= 0.999 {
                    border_native
                } else {
                    blend_px(base, border_native, b_cov)
                };
                mmap[off..off + 4].copy_from_slice(&final_px);
            }
        };

        // Top glow + rounded cap
        for y in gy1..mid_y1 {
            render_sdf_row(mmap, y);
        }

        // Fast middle rows (no corner rounding needed; 1D horizontal glow on left/right strips)
        let inner_x1 = (cx1 + bw_px).min(cx2);
        let inner_x2 = cx2.saturating_sub(bw_px).max(inner_x1);
        let inner_bytes = (inner_x2 - inner_x1) * 4;

        for y in mid_y1..mid_y2 {
            // Left outer glow strip
            for x in gx1..cx1 {
                let dist = cx1 as f32 - (x as f32 + 0.5);
                let g_alpha = glow_falloff(dist, glow_radius, max_glow_alpha);
                if g_alpha > 0.001 {
                    let off = y * stride + x * 4;
                    let glow_px = blend_px(read_px(&out.gray_bytes, off), border_native, g_alpha);
                    mmap[off..off + 4].copy_from_slice(&glow_px);
                }
            }

            if inner_bytes > 0 {
                let off = y * stride + inner_x1 * 4;
                mmap[off..off + inner_bytes]
                    .copy_from_slice(&out.color_bytes[off..off + inner_bytes]);
            }
            for x in (cx1..inner_x1).chain(inner_x2..cx2) {
                let off = y * stride + x * 4;
                if border_alpha >= 0.999 {
                    mmap[off..off + 4].copy_from_slice(&border_native);
                } else {
                    let blended = blend_px(read_px(&out.color_bytes, off), border_native, border_alpha);
                    mmap[off..off + 4].copy_from_slice(&blended);
                }
            }

            // Right outer glow strip
            for x in cx2..gx2 {
                let dist = (x as f32 + 0.5) - cx2 as f32;
                let g_alpha = glow_falloff(dist, glow_radius, max_glow_alpha);
                if g_alpha > 0.001 {
                    let off = y * stride + x * 4;
                    let glow_px = blend_px(read_px(&out.gray_bytes, off), border_native, g_alpha);
                    mmap[off..off + 4].copy_from_slice(&glow_px);
                }
            }
        }

        // Bottom rounded cap + glow
        for y in mid_y2..gy2 {
            render_sdf_row(mmap, y);
        }
    }

    // 3. Compute dirty bounding box (union of prev_px and drawn_px)
    let dirty = match (prev_px, drawn_px) {
        (Some(a), Some(b)) => (a.0.min(b.0), a.1.min(b.1), a.2.max(b.2), a.3.max(b.3)),
        (Some(a), None) => a,
        (None, Some(b)) => b,
        (None, None) => return None,
    };

    Some((drawn_px, dirty))
}

impl Dispatch<wl_registry::WlRegistry, ()> for OverlayState {
    fn event(
        state: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            match interface.as_str() {
                "wl_compositor" => {
                    state.compositor =
                        Some(registry.bind::<wl_compositor::WlCompositor, _, _>(
                            name,
                            version.min(6),
                            qh,
                            (),
                        ));
                }
                "wl_shm" => {
                    state.shm = Some(registry.bind::<wl_shm::WlShm, _, _>(name, 1, qh, ()));
                }
                "zwlr_layer_shell_v1" => {
                    state.layer_shell =
                        Some(registry.bind::<zwlr_layer_shell_v1::ZwlrLayerShellV1, _, _>(
                            name,
                            version.min(4),
                            qh,
                            (),
                        ));
                }
                "wp_viewporter" => {
                    state.viewporter =
                        Some(registry.bind::<wp_viewporter::WpViewporter, _, _>(name, 1, qh, ()));
                }
                "wp_cursor_shape_manager_v1" => {
                    state.cursor_shape_mgr = Some(
                        registry.bind::<wp_cursor_shape_manager_v1::WpCursorShapeManagerV1, _, _>(
                            name,
                            1,
                            qh,
                            (),
                        ),
                    );
                }
                "wl_seat" => {
                    state.seat =
                        Some(registry.bind::<wl_seat::WlSeat, _, _>(name, version.min(7), qh, ()));
                }
                "wl_output" => {
                    let idx = state.wl_outputs.len();
                    let wl_out = registry.bind::<wl_output::WlOutput, _, _>(
                        name,
                        version.min(4),
                        qh,
                        idx,
                    );
                    state.wl_outputs.push(WaylandOutputBinding {
                        wl_output: wl_out,
                        name: String::new(),
                        x: 0,
                        y: 0,
                    });
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<wl_output::WlOutput, usize> for OverlayState {
    fn event(
        state: &mut Self,
        _: &wl_output::WlOutput,
        event: wl_output::Event,
        &idx: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(out) = state.wl_outputs.get_mut(idx) else {
            return;
        };
        match event {
            wl_output::Event::Geometry { x, y, .. } => {
                out.x = x;
                out.y = y;
            }
            wl_output::Event::Name { name } => {
                out.name = name;
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_seat::WlSeat, ()> for OverlayState {
    fn event(
        state: &mut Self,
        seat: &wl_seat::WlSeat,
        event: wl_seat::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(caps),
        } = event
        {
            if caps.contains(wl_seat::Capability::Pointer) && state.pointer.is_none() {
                let ptr = seat.get_pointer(qh, ());
                if let Some(ref mgr) = state.cursor_shape_mgr {
                    state.cursor_shape_dev = Some(mgr.get_pointer(&ptr, qh, ()));
                }
                state.pointer = Some(ptr);
            }
            if caps.contains(wl_seat::Capability::Keyboard) && state.keyboard.is_none() {
                state.keyboard = Some(seat.get_keyboard(qh, ()));
            }
        }
    }
}

impl Dispatch<zwlr_layer_surface_v1::ZwlrLayerSurfaceV1, usize> for OverlayState {
    fn event(
        state: &mut Self,
        layer_surface: &zwlr_layer_surface_v1::ZwlrLayerSurfaceV1,
        event: zwlr_layer_surface_v1::Event,
        &overlay_idx: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwlr_layer_surface_v1::Event::Configure { serial, .. } => {
                layer_surface.ack_configure(serial);
                if let Some(overlay) = state.overlays.get_mut(overlay_idx) {
                    overlay.configured = true;
                    let out = &state.captured[overlay.output_idx];
                    overlay.surface.attach(Some(&overlay.buffer), 0, 0);
                    overlay
                        .surface
                        .damage_buffer(0, 0, out.width as i32, out.height as i32);
                    overlay.surface.commit();
                }
            }
            zwlr_layer_surface_v1::Event::Closed => {
                state.result = Some(SelectionResult::Cancelled);
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_pointer::WlPointer, ()> for OverlayState {
    fn event(
        state: &mut Self,
        pointer: &wl_pointer::WlPointer,
        event: wl_pointer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_pointer::Event::Enter {
                serial,
                surface,
                surface_x,
                surface_y,
            } => {
                let found = state
                    .overlays
                    .iter()
                    .position(|o| o.surface == surface);
                state.active_overlay_idx = found;
                if let Some(idx) = found {
                    let out = &state.captured[state.overlays[idx].output_idx];
                    state.pointer_gx = out.logical_x as f64 + surface_x;
                    state.pointer_gy = out.logical_y as f64 + surface_y;
                    if state.is_selecting {
                        state.end_x = state.pointer_gx;
                        state.end_y = state.pointer_gy;
                        state.needs_redraw = true;
                    }
                }

                if let Some(ref shape_dev) = state.cursor_shape_dev {
                    shape_dev.set_shape(
                        serial,
                        wp_cursor_shape_device_v1::Shape::Crosshair,
                    );
                } else if let (Some(theme), Some(csurf)) =
                    (&mut state.cursor_theme, &state.cursor_surface)
                {
                    if let Some(cursor) = theme.get_cursor("crosshair") {
                        let image = &cursor[0];
                        let (hx, hy) = image.hotspot();
                        csurf.attach(Some(image), 0, 0);
                        csurf.damage_buffer(0, 0, image.dimensions().0 as i32, image.dimensions().1 as i32);
                        csurf.commit();
                        pointer.set_cursor(serial, Some(csurf), hx as i32, hy as i32);
                    }
                }
            }
            wl_pointer::Event::Motion {
                surface_x,
                surface_y,
                ..
            } => {
                if let Some(idx) = state.active_overlay_idx {
                    let out = &state.captured[state.overlays[idx].output_idx];
                    state.pointer_gx = out.logical_x as f64 + surface_x;
                    state.pointer_gy = out.logical_y as f64 + surface_y;
                    if state.is_selecting {
                        state.end_x = state.pointer_gx;
                        state.end_y = state.pointer_gy;
                        state.needs_redraw = true;
                    }
                }
            }
            wl_pointer::Event::Button {
                button,
                state: WEnum::Value(btn_state),
                ..
            } => {
                if button == BTN_LEFT {
                    match btn_state {
                        wl_pointer::ButtonState::Pressed => {
                            state.is_selecting = true;
                            state.start_x = state.pointer_gx;
                            state.start_y = state.pointer_gy;
                            state.end_x = state.pointer_gx;
                            state.end_y = state.pointer_gy;
                            state.needs_redraw = true;
                        }
                        wl_pointer::ButtonState::Released => {
                            if state.is_selecting {
                                let rect = LogicalRect::from_points(
                                    state.start_x,
                                    state.start_y,
                                    state.end_x,
                                    state.end_y,
                                );
                                if rect.width >= 1 && rect.height >= 1 {
                                    state.result = Some(SelectionResult::Selected(rect));
                                } else {
                                    state.is_selecting = false;
                                    state.needs_redraw = true;
                                }
                            }
                        }
                        _ => {}
                    }
                } else if button == BTN_RIGHT
                    && btn_state == wl_pointer::ButtonState::Pressed
                {
                    state.result = Some(SelectionResult::Cancelled);
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_keyboard::WlKeyboard, ()> for OverlayState {
    fn event(
        state: &mut Self,
        _: &wl_keyboard::WlKeyboard,
        event: wl_keyboard::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_keyboard::Event::Key {
            key,
            state: WEnum::Value(wl_keyboard::KeyState::Pressed),
            ..
        } = event
        {
            if key == KEY_ESC {
                state.result = Some(SelectionResult::Cancelled);
            }
        }
    }
}

impl Dispatch<wl_callback::WlCallback, usize> for OverlayState {
    fn event(
        state: &mut Self,
        _: &wl_callback::WlCallback,
        event: wl_callback::Event,
        &overlay_idx: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_callback::Event::Done { .. } = event {
            if let Some(overlay) = state.overlays.get_mut(overlay_idx) {
                overlay.frame_pending = false;
            }
            if state.is_selecting {
                state.needs_redraw = true;
            }
        }
    }
}

delegate_noop!(OverlayState: ignore wl_compositor::WlCompositor);
delegate_noop!(OverlayState: ignore wl_surface::WlSurface);
delegate_noop!(OverlayState: ignore wl_shm::WlShm);
delegate_noop!(OverlayState: ignore wl_shm_pool::WlShmPool);
delegate_noop!(OverlayState: ignore wl_buffer::WlBuffer);
delegate_noop!(OverlayState: ignore zwlr_layer_shell_v1::ZwlrLayerShellV1);
delegate_noop!(OverlayState: ignore wp_viewporter::WpViewporter);
delegate_noop!(OverlayState: ignore wp_viewport::WpViewport);
delegate_noop!(OverlayState: ignore wp_cursor_shape_manager_v1::WpCursorShapeManagerV1);
delegate_noop!(OverlayState: ignore wp_cursor_shape_device_v1::WpCursorShapeDeviceV1);

/// Show a fullscreen frozen black-and-white overlay across all outputs.
/// Dragging with the mouse reveals the selected region in original color;
/// releasing the mouse finishes and returns `SelectionResult::Selected(rect)`.
pub fn run_selection_overlay(captured: Arc<Vec<CapturedOutput>>) -> Result<SelectionResult> {
    let conn = Connection::connect_to_env().context("Failed to connect to Wayland display")?;
    let mut event_queue = conn.new_event_queue();
    let qh = event_queue.handle();

    let style = OverlayStyle::load();
    let mut state = OverlayState::new(Arc::clone(&captured), style);
    let display = conn.display();
    let _registry = display.get_registry(&qh, ());

    // Roundtrip 1: bind globals
    event_queue.roundtrip(&mut state)?;
    // Roundtrip 2: receive wl_output names/geometry and wl_seat capabilities
    event_queue.roundtrip(&mut state)?;

    let compositor = state
        .compositor
        .as_ref()
        .context("Compositor does not expose wl_compositor")?
        .clone();
    let shm = state
        .shm
        .as_ref()
        .context("Compositor does not expose wl_shm")?
        .clone();
    let layer_shell = state
        .layer_shell
        .as_ref()
        .context("Compositor does not expose zwlr_layer_shell_v1")?
        .clone();

    if state.cursor_shape_mgr.is_none() {
        state.cursor_surface = Some(compositor.create_surface(&qh, ()));
        state.cursor_theme = CursorTheme::load(&conn, shm.clone(), 24).ok();
    }

    // Create one fullscreen overlay layer surface per captured output
    for (cap_idx, cap) in captured.iter().enumerate() {
        let wl_out = state
            .wl_outputs
            .iter()
            .find(|o| !o.name.is_empty() && o.name == cap.name)
            .or_else(|| {
                state
                    .wl_outputs
                    .iter()
                    .find(|o| o.x == cap.logical_x && o.y == cap.logical_y)
            })
            .or_else(|| state.wl_outputs.get(cap_idx))
            .map(|o| &o.wl_output);

        let surface = compositor.create_surface(&qh, ());
        let viewport = state
            .viewporter
            .as_ref()
            .map(|vp| {
                let v = vp.get_viewport(&surface, &qh, ());
                v.set_destination(cap.logical_width, cap.logical_height);
                v
            });

        let overlay_idx = state.overlays.len();
        let layer_surface = layer_shell.get_layer_surface(
            &surface,
            wl_out,
            zwlr_layer_shell_v1::Layer::Overlay,
            "colorsnap".to_string(),
            &qh,
            overlay_idx,
        );
        layer_surface.set_anchor(
            zwlr_layer_surface_v1::Anchor::Top
                | zwlr_layer_surface_v1::Anchor::Bottom
                | zwlr_layer_surface_v1::Anchor::Left
                | zwlr_layer_surface_v1::Anchor::Right,
        );
        layer_surface.set_exclusive_zone(-1);
        layer_surface.set_keyboard_interactivity(
            zwlr_layer_surface_v1::KeyboardInteractivity::Exclusive,
        );
        layer_surface.set_size(0, 0);
        surface.commit();

        let size = (cap.stride * cap.height) as usize;
        let file = tempfile::tempfile().context("Failed to create overlay SHM tempfile")?;
        file.set_len(size as u64)?;
        let mut mmap = unsafe { MmapMut::map_mut(&file) }?;
        mmap.copy_from_slice(&cap.gray_bytes);

        let pool = shm.create_pool(file.as_fd(), size as i32, &qh, ());
        let buffer = pool.create_buffer(
            0,
            cap.width as i32,
            cap.height as i32,
            cap.stride as i32,
            shm_format_for(cap.format),
            &qh,
            (),
        );

        state.overlays.push(SurfaceOverlay {
            output_idx: cap_idx,
            surface,
            layer_surface,
            viewport,
            configured: false,
            frame_pending: false,
            last_drawn_px: None,
            _file: file,
            mmap,
            _pool: pool,
            buffer,
        });
    }

    conn.flush()?;

    while state.result.is_none() {
        event_queue.blocking_dispatch(&mut state)?;
        if state.result.is_none() && state.needs_redraw {
            state.redraw_all(&qh);
            conn.flush()?;
        }
    }

    let result = state.result.unwrap_or(SelectionResult::Cancelled);

    // Immediately tear down all overlay surfaces so the screen unfreezes before PNG encoding
    for overlay in state.overlays {
        overlay.layer_surface.destroy();
        if let Some(vp) = overlay.viewport {
            vp.destroy();
        }
        overlay.surface.destroy();
    }
    let _ = conn.flush();

    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::image_ops::{CapturedOutput, PixelFormat};

    #[test]
    fn test_glow_falloff_monotonic_and_bounded() {
        let radius = 28.0;
        let max_alpha = 0.65;
        assert_eq!(glow_falloff(0.0, radius, max_alpha), max_alpha);
        assert_eq!(glow_falloff(radius, radius, max_alpha), 0.0);
        assert_eq!(glow_falloff(radius + 5.0, radius, max_alpha), 0.0);

        let a1 = glow_falloff(2.0, radius, max_alpha);
        let a2 = glow_falloff(10.0, radius, max_alpha);
        let a3 = glow_falloff(20.0, radius, max_alpha);
        assert!(a1 > a2 && a2 > a3 && a3 > 0.0);
    }

    #[test]
    fn test_update_overlay_dirty_renders_and_restores_glow() {
        let w = 120u32;
        let h = 120u32;
        let stride = w * 4;
        // Black background in color and gray so glow color is directly visible
        let raw = vec![0u8; (stride * h) as usize];
        let out = CapturedOutput::new(
            "test".to_string(),
            0,
            0,
            w as i32,
            h as i32,
            w,
            h,
            stride,
            PixelFormat::Xrgb8888,
            raw,
            false,
            0,
        );
        let mut mmap = MmapMut::map_anon((stride * h) as usize).unwrap();
        mmap.copy_from_slice(&out.gray_bytes);

        let style = OverlayStyle {
            border_rgba: [200, 100, 250, 255],
            border_width: 2.0,
            corner_radius: 6.0,
            glow_radius: 20.0,
            glow_intensity: 0.65,
        };

        let sel = Some(LogicalRect {
            x: 40,
            y: 40,
            width: 40,
            height: 40,
        });

        let (drawn_px, dirty) = update_overlay_dirty(&out, &mut mmap, None, sel, &style).unwrap();
        assert_eq!(drawn_px, Some((20, 20, 100, 100)));
        assert_eq!(dirty, (20, 20, 100, 100));

        // Pixel 4px left of the selection (x=36, y=60) should have non-zero glow
        let glow_off = (60 * stride as usize) + 36 * 4;
        assert!(mmap[glow_off] > 0 || mmap[glow_off + 1] > 0 || mmap[glow_off + 2] > 0);

        // Pixel outside glow radius (x=10, y=60) should remain untouched grayscale (0)
        let far_off = (60 * stride as usize) + 10 * 4;
        assert_eq!(&mmap[far_off..far_off + 3], &[0, 0, 0]);

        // Clearing selection should restore all glow pixels back to grayscale
        let (cleared_px, clear_dirty) =
            update_overlay_dirty(&out, &mut mmap, drawn_px, None, &style).unwrap();
        assert_eq!(cleared_px, None);
        assert_eq!(clear_dirty, (20, 20, 100, 100));
        assert_eq!(&mmap[glow_off..glow_off + 3], &[0, 0, 0]);
    }
}

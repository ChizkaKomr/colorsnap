use crate::image_ops::{CapturedOutput, PixelFormat};
use anyhow::{Context, Result, anyhow};
use memmap2::MmapMut;
use std::fs::File;
use std::os::fd::AsFd;
use wayland_client::protocol::{
    wl_buffer, wl_output, wl_registry, wl_shm, wl_shm_pool,
};
use wayland_client::{Connection, Dispatch, QueueHandle, WEnum, delegate_noop};
use wayland_protocols::xdg::xdg_output::zv1::client::{
    zxdg_output_manager_v1, zxdg_output_v1,
};
use wayland_protocols_wlr::screencopy::v1::client::{
    zwlr_screencopy_frame_v1, zwlr_screencopy_manager_v1,
};

#[derive(Default)]
struct OutputInfo {
    wl_output: Option<wl_output::WlOutput>,
    xdg_output: Option<zxdg_output_v1::ZxdgOutputV1>,
    name: String,
    logical_x: i32,
    logical_y: i32,
    logical_width: i32,
    logical_height: i32,
    mode_width: i32,
    mode_height: i32,
    scale: i32,
}

struct PendingBuffer {
    format: PixelFormat,
    wl_format: wl_shm::Format,
    width: u32,
    height: u32,
    stride: u32,
}

#[derive(PartialEq, Eq)]
enum FrameStatus {
    Pending,
    Ready,
    Failed,
}

struct FrameState {
    output_idx: usize,
    pending: Option<PendingBuffer>,
    copy_requested: bool,
    y_invert: bool,
    status: FrameStatus,
    _file: Option<File>,
    mmap: Option<MmapMut>,
    _pool: Option<wl_shm_pool::WlShmPool>,
    _buffer: Option<wl_buffer::WlBuffer>,
}

struct CaptureState {
    shm: Option<wl_shm::WlShm>,
    screencopy_mgr: Option<(zwlr_screencopy_manager_v1::ZwlrScreencopyManagerV1, u32)>,
    xdg_output_mgr: Option<zxdg_output_manager_v1::ZxdgOutputManagerV1>,
    outputs: Vec<OutputInfo>,
    frames: Vec<FrameState>,
}

impl CaptureState {
    fn new() -> Self {
        Self {
            shm: None,
            screencopy_mgr: None,
            xdg_output_mgr: None,
            outputs: Vec::new(),
            frames: Vec::new(),
        }
    }
}

impl Dispatch<wl_registry::WlRegistry, ()> for CaptureState {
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
                "wl_shm" => {
                    state.shm = Some(registry.bind::<wl_shm::WlShm, _, _>(name, 1, qh, ()));
                }
                "zwlr_screencopy_manager_v1" => {
                    let v = version.min(3);
                    let mgr = registry
                        .bind::<zwlr_screencopy_manager_v1::ZwlrScreencopyManagerV1, _, _>(
                            name,
                            v,
                            qh,
                            (),
                        );
                    state.screencopy_mgr = Some((mgr, v));
                }
                "zxdg_output_manager_v1" => {
                    let v = version.min(3);
                    state.xdg_output_mgr = Some(
                        registry.bind::<zxdg_output_manager_v1::ZxdgOutputManagerV1, _, _>(
                            name,
                            v,
                            qh,
                            (),
                        ),
                    );
                }
                "wl_output" => {
                    let idx = state.outputs.len();
                    let v = version.min(4);
                    let output = registry.bind::<wl_output::WlOutput, _, _>(name, v, qh, idx);
                    state.outputs.push(OutputInfo {
                        wl_output: Some(output),
                        scale: 1,
                        ..Default::default()
                    });
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<wl_output::WlOutput, usize> for CaptureState {
    fn event(
        state: &mut Self,
        _: &wl_output::WlOutput,
        event: wl_output::Event,
        &idx: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(out) = state.outputs.get_mut(idx) else {
            return;
        };
        match event {
            wl_output::Event::Geometry { x, y, .. } => {
                if out.logical_width == 0 {
                    out.logical_x = x;
                    out.logical_y = y;
                }
            }
            wl_output::Event::Mode {
                flags,
                width,
                height,
                ..
            } => {
                if let WEnum::Value(f) = flags {
                    if f.contains(wl_output::Mode::Current) {
                        out.mode_width = width;
                        out.mode_height = height;
                    }
                }
            }
            wl_output::Event::Scale { factor } => {
                out.scale = factor.max(1);
            }
            wl_output::Event::Name { name } => {
                if out.name.is_empty() {
                    out.name = name;
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<zxdg_output_v1::ZxdgOutputV1, usize> for CaptureState {
    fn event(
        state: &mut Self,
        _: &zxdg_output_v1::ZxdgOutputV1,
        event: zxdg_output_v1::Event,
        &idx: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(out) = state.outputs.get_mut(idx) else {
            return;
        };
        match event {
            zxdg_output_v1::Event::LogicalPosition { x, y } => {
                out.logical_x = x;
                out.logical_y = y;
            }
            zxdg_output_v1::Event::LogicalSize { width, height } => {
                out.logical_width = width;
                out.logical_height = height;
            }
            zxdg_output_v1::Event::Name { name } => {
                out.name = name;
            }
            _ => {}
        }
    }
}

fn map_shm_format(fmt: wl_shm::Format) -> Option<PixelFormat> {
    match fmt {
        wl_shm::Format::Argb8888 => Some(PixelFormat::Argb8888),
        wl_shm::Format::Xrgb8888 => Some(PixelFormat::Xrgb8888),
        wl_shm::Format::Abgr8888 => Some(PixelFormat::Abgr8888),
        wl_shm::Format::Xbgr8888 => Some(PixelFormat::Xbgr8888),
        _ => None,
    }
}

fn start_frame_copy(
    shm: &wl_shm::WlShm,
    frame: &zwlr_screencopy_frame_v1::ZwlrScreencopyFrameV1,
    fstate: &mut FrameState,
    qh: &QueueHandle<CaptureState>,
) -> Result<()> {
    if fstate.copy_requested {
        return Ok(());
    }
    let Some(pending) = fstate.pending.as_ref() else {
        return Err(anyhow!("No supported SHM buffer format offered by compositor"));
    };

    let size = (pending.stride * pending.height) as usize;
    let file = tempfile::tempfile().context("Failed to create SHM tempfile")?;
    file.set_len(size as u64)
        .context("Failed to resize SHM tempfile")?;
    let mmap = unsafe { MmapMut::map_mut(&file) }.context("Failed to mmap SHM buffer")?;

    let pool = shm.create_pool(file.as_fd(), size as i32, qh, ());
    let buffer = pool.create_buffer(
        0,
        pending.width as i32,
        pending.height as i32,
        pending.stride as i32,
        pending.wl_format,
        qh,
        (),
    );

    frame.copy(&buffer);

    fstate._file = Some(file);
    fstate.mmap = Some(mmap);
    fstate._pool = Some(pool);
    fstate._buffer = Some(buffer);
    fstate.copy_requested = true;
    Ok(())
}

impl Dispatch<zwlr_screencopy_frame_v1::ZwlrScreencopyFrameV1, usize> for CaptureState {
    fn event(
        state: &mut Self,
        frame: &zwlr_screencopy_frame_v1::ZwlrScreencopyFrameV1,
        event: zwlr_screencopy_frame_v1::Event,
        &frame_idx: &usize,
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        let mgr_ver = state.screencopy_mgr.as_ref().map(|(_, v)| *v).unwrap_or(1);
        let shm = state.shm.clone();
        let Some(fstate) = state.frames.get_mut(frame_idx) else {
            return;
        };

        match event {
            zwlr_screencopy_frame_v1::Event::Buffer {
                format: WEnum::Value(wl_fmt),
                width,
                height,
                stride,
            } => {
                if let Some(pf) = map_shm_format(wl_fmt) {
                    if fstate.pending.is_none() {
                        fstate.pending = Some(PendingBuffer {
                            format: pf,
                            wl_format: wl_fmt,
                            width,
                            height,
                            stride,
                        });
                    }
                    if mgr_ver < 3 {
                        if let Some(ref shm) = shm {
                            if start_frame_copy(shm, frame, fstate, qh).is_err() {
                                fstate.status = FrameStatus::Failed;
                            }
                        }
                    }
                }
            }
            zwlr_screencopy_frame_v1::Event::BufferDone => {
                if let Some(ref shm) = shm {
                    if start_frame_copy(shm, frame, fstate, qh).is_err() {
                        fstate.status = FrameStatus::Failed;
                    }
                }
            }
            zwlr_screencopy_frame_v1::Event::Flags {
                flags: WEnum::Value(flags),
            } => {
                if flags.contains(zwlr_screencopy_frame_v1::Flags::YInvert) {
                    fstate.y_invert = true;
                }
            }
            zwlr_screencopy_frame_v1::Event::Ready { .. } => {
                fstate.status = FrameStatus::Ready;
            }
            zwlr_screencopy_frame_v1::Event::Failed => {
                fstate.status = FrameStatus::Failed;
            }
            _ => {}
        }
    }
}

delegate_noop!(CaptureState: ignore wl_shm::WlShm);
delegate_noop!(CaptureState: ignore wl_shm_pool::WlShmPool);
delegate_noop!(CaptureState: ignore wl_buffer::WlBuffer);
delegate_noop!(CaptureState: ignore zwlr_screencopy_manager_v1::ZwlrScreencopyManagerV1);
delegate_noop!(CaptureState: ignore zxdg_output_manager_v1::ZxdgOutputManagerV1);

/// Capture all active Wayland outputs immediately using `zwlr_screencopy_manager_v1`.
pub fn capture_all_outputs(blur_radius: usize) -> Result<Vec<CapturedOutput>> {
    let conn = Connection::connect_to_env().context("Failed to connect to Wayland display")?;
    let mut event_queue = conn.new_event_queue();
    let qh = event_queue.handle();

    let mut state = CaptureState::new();
    let display = conn.display();
    let _registry = display.get_registry(&qh, ());

    // Roundtrip 1: discover globals & wl_outputs
    event_queue
        .roundtrip(&mut state)
        .context("Wayland roundtrip failed")?;

    if state.shm.is_none() {
        anyhow::bail!("Compositor does not expose wl_shm");
    }
    if state.screencopy_mgr.is_none() {
        anyhow::bail!(
            "Compositor does not expose zwlr_screencopy_manager_v1 (required for screen capture)"
        );
    }
    if state.outputs.is_empty() {
        anyhow::bail!("No Wayland outputs found");
    }

    // Bind xdg_output for accurate logical geometry (if supported)
    if let Some(ref xdg_mgr) = state.xdg_output_mgr {
        for (idx, out) in state.outputs.iter_mut().enumerate() {
            if let Some(ref wl_out) = out.wl_output {
                out.xdg_output = Some(xdg_mgr.get_xdg_output(wl_out, &qh, idx));
            }
        }
    }

    // Roundtrip 2: receive wl_output and xdg_output properties
    event_queue
        .roundtrip(&mut state)
        .context("Wayland roundtrip for output info failed")?;

    // Start screencopy for every output
    let (mgr, _) = state.screencopy_mgr.as_ref().unwrap().clone();
    let mut frame_objs = Vec::with_capacity(state.outputs.len());
    for (idx, out) in state.outputs.iter().enumerate() {
        let wl_out = out.wl_output.as_ref().unwrap();
        let frame_idx = state.frames.len();
        state.frames.push(FrameState {
            output_idx: idx,
            pending: None,
            copy_requested: false,
            y_invert: false,
            status: FrameStatus::Pending,
            _file: None,
            mmap: None,
            _pool: None,
            _buffer: None,
        });
        let frame = mgr.capture_output(0, wl_out, &qh, frame_idx);
        frame_objs.push(frame);
    }

    // Dispatch until all frames are Ready or Failed
    while state
        .frames
        .iter()
        .any(|f| f.status == FrameStatus::Pending)
    {
        event_queue
            .blocking_dispatch(&mut state)
            .context("Wayland dispatch failed during screencopy")?;
    }

    let mut captured = Vec::with_capacity(state.frames.len());
    for (i, fstate) in state.frames.into_iter().enumerate() {
        frame_objs[i].destroy();
        if fstate.status == FrameStatus::Failed {
            anyhow::bail!("Screencopy failed for output {}", state.outputs[fstate.output_idx].name);
        }
        let pending = fstate
            .pending
            .ok_or_else(|| anyhow!("Missing buffer metadata from screencopy"))?;
        let mmap = fstate
            .mmap
            .ok_or_else(|| anyhow!("Missing mapped buffer from screencopy"))?;

        let out_info = &state.outputs[fstate.output_idx];
        let logical_w = if out_info.logical_width > 0 {
            out_info.logical_width
        } else if out_info.mode_width > 0 {
            out_info.mode_width / out_info.scale.max(1)
        } else {
            pending.width as i32
        };
        let logical_h = if out_info.logical_height > 0 {
            out_info.logical_height
        } else if out_info.mode_height > 0 {
            out_info.mode_height / out_info.scale.max(1)
        } else {
            pending.height as i32
        };

        let name = if out_info.name.is_empty() {
            format!("output-{}", fstate.output_idx)
        } else {
            out_info.name.clone()
        };

        captured.push(CapturedOutput::new(
            name,
            out_info.logical_x,
            out_info.logical_y,
            logical_w,
            logical_h,
            pending.width,
            pending.height,
            pending.stride,
            pending.format,
            mmap.to_vec(),
            fstate.y_invert,
            blur_radius,
        ));
    }

    Ok(captured)
}

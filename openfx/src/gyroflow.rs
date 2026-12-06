use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering::SeqCst;
use ofx::*;
use super::fuscript::*;
use gyroflow_plugin_base::*;
use gyroflow_plugin_base::parking_lot::{ Mutex, RwLock };
use gyroflow_plugin_base::lru::LruCache;

plugin_module!(
    "xyz.gyroflow",
    ApiVersion(1),
    PluginVersion(1, 2),
    GyroflowPlugin::default
);

#[derive(Default)]
struct GyroflowPlugin {
    gyroflow_plugin: GyroflowPluginBase,
}

pub fn frame_from_timetype(time: TimeType) -> f64 {
    match time {
        TimeType::Frame(x) => x,
        TimeType::FrameOrMicrosecond((Some(x), _)) => x,
        _ => panic!("Shouldn't happen"),
    }
}

define_params!(ParamHandler {
    strings: [
        Status              => status:           ParamHandle<String>,
        InstanceId          => instance_id:      ParamHandle<String>,
        ProjectData         => project_data:     ParamHandle<String>,
        EmbeddedLensProfile => embedded_lens:    ParamHandle<String>,
        EmbeddedPreset      => embedded_preset:  ParamHandle<String>,
        ProjectPath         => project_path:     ParamHandle<String>,
        OpenGyroflow        => open_in_gyroflow: ParamHandle<String>,
        ReloadProject       => reload_project:   ParamHandle<String>,
        OutputSizeSwap      => output_swap:      ParamHandle<String>,
        OutputSizeToTimeline=> output_size_fit:  ParamHandle<String>,
        LoadedProject       => loaded_project:   ParamHandle<String>,
        LoadedPreset        => loaded_preset:    ParamHandle<String>,
        LoadedLens          => loaded_lens:      ParamHandle<String>,
    ],
    bools: [
        DisableStretch        => disable_stretch:         ParamHandle<bool>,
        ToggleOverview        => toggle_overview:         ParamHandle<bool>,
        DontDrawOutside       => dont_draw_outside:       ParamHandle<bool>,
        IncludeProjectData    => include_project_data:    ParamHandle<bool>,
        UseGyroflowsKeyframes => use_gyroflows_keyframes: ParamHandle<bool>,
    ],
    f64s: [
        InputRotation         => input_rotation:           ParamHandle<Double>,
        Fov                   => fov:                      ParamHandle<Double>,
        Smoothness            => smoothness:               ParamHandle<Double>,
        ZoomLimit             => zoom_limit:               ParamHandle<Double>,
        LensCorrectionStrength=> lens_correction_strength: ParamHandle<Double>,
        HorizonLockAmount     => horizon_lock_amount:      ParamHandle<Double>,
        HorizonLockRoll       => horizon_lock_roll:        ParamHandle<Double>,
        // PositionX             => positionx:                ParamHandle<Double>,
        // PositionY             => positiony:                ParamHandle<Double>,
        AdditionalYaw         => additional_yaw:           ParamHandle<Double>,
        AdditionalPitch       => additional_pitch:         ParamHandle<Double>,
        Rotation              => rotation:                 ParamHandle<Double>,
        VideoSpeed            => video_speed:              ParamHandle<Double>,
        OutputWidth           => output_width:             ParamHandle<Double>,
        OutputHeight          => output_height:            ParamHandle<Double>,
        //FusionStartFrame      => fusion_start_frame:       ParamHandle<Double>,
    ],
    i32s: [
        Interpolation         => interpolation:            ParamHandle<Int>,
        IntegrationMethod     => integration_method:       ParamHandle<Int>,
    ],

    get_string:  _s p    { Ok(p.get_value()?) },
    set_string:  _s p, v { Ok(p.set_value(v.into())?) },
    get_bool:    _s p    { Ok(p.get_value() ?) },
    set_bool:    _s p, v { Ok(p.set_value(v)?) },
    get_f64:     _s p    { Ok(p.get_value() ?) },
    set_f64:     _s p, v { Ok(p.set_value(v)?) },
    get_i32:     _s p    { Ok(p.get_value() ?) },
    set_i32:     _s p, v { Ok(p.set_value(v)?) },
    set_label:   _s p, l { Ok(p.set_label(l)?) },
    set_hint:    _s p, h { Ok(p.set_hint(h) ?) },
    set_enabled: _s p, e { Ok(p.set_enabled(e)?) },
    get_bool_at_time: _s p, t    { Ok(p.get_value_at_time(frame_from_timetype(t))?) },
    get_f64_at_time:  _s p, t    { Ok(p.get_value_at_time(frame_from_timetype(t))?) },
    set_f64_at_time:  _s p, t, v { Ok(p.set_value_at_time(frame_from_timetype(t), v)?) },
    is_keyframed: _s p { p.get_num_keys().unwrap_or_default() > 0 },
    get_keyframes: _s p {
        let num_keys = p.get_num_keys().unwrap_or_default();
        let mut ret = Vec::with_capacity(num_keys as usize);
        for i in 0..num_keys {
            if let Ok(time) = p.get_key_time(i) {
                if let Ok(val) = p.get_value_at_time(time) {
                    ret.push((TimeType::Frame(time), val));
                }
            }
        }
        ret
    },
    clear_keyframes: _s p { Ok(p.delete_all_keys()?) },
});

struct InstanceData {
    source_clip: ClipInstance,
    output_clip: ClipInstance,

    params: ParamHandler,
    plugin: GyroflowPluginBaseInstance,
    supports_output_size: bool,
    is_fusion_page: bool,
    file_path: Option<String>,

    /// How Resolve fits the clip into the timeline on the Edit and Color pages: "Auto" (0) asks Resolve, see `scaling()`
    timeline_scaling: ParamHandle<Int>,
    /// How far the zoom keeps the output inside the part of a cropped clip Resolve hands: 0 the whole clip, 100 that part
    crop_zoom: ParamHandle<Double>,
    /// The clip's file, to find it on the timeline
    src_file_path: Option<String>,
    resolve_scaling: Arc<Mutex<Option<ResolveScaling>>>,
    resolve_scaling_pending: Arc<AtomicBool>,
    /// The timeline size Resolve's scaling was last asked for at: it's asked again when the timeline changes
    resolve_scaling_asked_for: (usize, usize),
    /// The source buffer's bounds and region of definition last logged, to log each new pair once
    last_logged_source: Option<[i32; 8]>,

    current_file_info_pending: Arc<AtomicBool>,
    current_file_info: Arc<Mutex<Option<CurrentFileInfo>>>,
}

impl InstanceData {
    /// How the host put the clip into the input buffer of `source_size` (at full resolution): only the Edit and Color pages
    /// hand the timeline, with the clip fitted into it by the "Mismatched resolution" setting or the clip's own "Scaling"
    fn scaling(&mut self, source_size: (usize, usize)) -> (HostScaling, Option<(usize, usize)>) {
        if !self.plugin.fixed_output_size {
            return (HostScaling::Fit, None);
        }
        let manual = self.timeline_scaling.get_value().unwrap_or_default();
        if manual == 0 && source_size != self.resolve_scaling_asked_for && source_size.0 >= 320 && source_size.1 >= 320 {
            if let Some(path) = self.src_file_path.clone() {
                self.resolve_scaling_asked_for = source_size;
                ResolveScaling::query(path, self.resolve_scaling.clone(), self.resolve_scaling_pending.clone(), std::time::Duration::from_secs(3));
            }
        }
        let detected = *self.resolve_scaling.lock();
        let native_size = detected.and_then(|x| x.native_size);
        match manual {
            1 => (HostScaling::Fit,        native_size),
            2 => (HostScaling::Fill,       native_size),
            3 => (HostScaling::CenterCrop, native_size),
            4 => (HostScaling::Stretch,    native_size),
            _ => (detected.map(|x| x.scaling).unwrap_or_default(), native_size),
        }
    }

    /// The timeline's size on the Edit and Color pages, where the output is the timeline. Resolve renders the clip's
    /// thumbnails through the effect too, in buffers of the clip's shape (504x284 for a 16:9 clip in a vertical timeline),
    /// and taking the output's shape from those would set the stabilization to that shape and back for every thumbnail,
    /// each time with the zoom worked out for the other one
    fn timeline_size(&self) -> Option<(usize, usize)> {
        if !self.plugin.fixed_output_size { return None; }
        let rod = self.source_clip.get_region_of_definition(0.0).ok()?;
        let size = ((rod.x2 - rod.x1).round() as usize, (rod.y2 - rod.y1).round() as usize);
        (size.0 >= 16 && size.1 >= 16).then_some(size)
    }

    fn stab_manager(&mut self, manager_cache: &Mutex<LruCache<String, Arc<StabilizationManager>>>, output_rect: RectI, loading_pending_video_file: bool) -> Result<Arc<StabilizationManager>> {
        /*let source_rect = self.source_clip.get_region_of_definition(0.0)?;
        let mut source_rect = RectI {
            x1: source_rect.x1 as i32,
            x2: source_rect.x2 as i32,
            y1: source_rect.y1 as i32,
            y2: source_rect.y2 as i32
        };
        if source_rect.x1 != output_rect.x1 || source_rect.x2 != output_rect.x2 || source_rect.y1 != output_rect.y1 || source_rect.y2 != output_rect.y2 {
            source_rect = self.source_clip.get_image(0.0)?.get_bounds()?;
        }
        let in_size = ((source_rect.x2 - source_rect.x1) as usize, (source_rect.y2 - source_rect.y1) as usize);*/
        let mut out_size = ((output_rect.x2 - output_rect.x1) as usize, (output_rect.y2 - output_rect.y1) as usize);
        if let Some(timeline) = self.timeline_size() {
            // The output has the timeline's shape, whatever the buffer of this render (see `timeline_size`)
            out_size = timeline;
        }

        self.plugin.stab_manager(&mut self.params, manager_cache, out_size, loading_pending_video_file).map_err(|e| {
            log::error!("plugin.stab_manager error: {e:?}");
            Error::UnknownError
        })
    }
    pub fn check_pending_file_info(&mut self) -> Result<bool> { // -> is_video_file
        if self.current_file_info_pending.load(SeqCst) {
            self.current_file_info_pending.store(false, SeqCst);
            let lock = self.current_file_info.lock();
            if let Some(ref current_file) = *lock {
                if let Some(proj) = &current_file.project_path {
                    self.params.set_string(Params::ProjectPath, &proj).unwrap(); // TODO: unwrap
                } else {
                    // Try to use the video directly
                    self.params.set_string(Params::ProjectPath, &current_file.file_path).unwrap(); // TODO: unwrap
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }
}

impl Execute for GyroflowPlugin {
    #[allow(clippy::float_cmp)]
    fn execute(&mut self, _plugin_context: &PluginContext, action: &mut Action) -> Result<Int> {
        use Action::*;

        match *action {
            Render(ref mut effect, ref in_args) => {
                let _time = std::time::Instant::now();

                let time = in_args.get_time()?;
                let instance_data: &mut InstanceData = effect.get_instance_data()?;

                if let Some(path) = instance_data.file_path.take() {
                    instance_data.src_file_path = Some(path.clone());
                    let project_path = instance_data.params.get_string(Params::ProjectPath).unwrap_or_default();
                    let new_project_path = gyroflow_plugin_base::GyroflowPluginBase::get_project_path(&path).unwrap_or(path);
                    if project_path.is_empty() || project_path != new_project_path {
                        let _ = instance_data.params.set_string(Params::ProjectPath, &new_project_path);
                    }
                }

                let loading_pending_video_file = instance_data.check_pending_file_info()?;

                let output_image = if in_args.get_opengl_enabled().unwrap_or_default() {
                    instance_data.output_clip.load_texture_mut(time, None)?
                } else {
                    instance_data.output_clip.get_image_mut(time)?
                };
                let output_image = output_image.borrow_mut();

                let output_rect: RectI = output_image.get_region_of_definition()?;

                let stab = instance_data.stab_manager(&self.gyroflow_plugin.manager_cache, output_rect, loading_pending_video_file)?;

                if !instance_data.supports_output_size {
                    let _ = instance_data.params.output_width.set_enabled(false);
                    let _ = instance_data.params.output_height.set_enabled(false);
                    let _ = instance_data.params.output_swap.set_enabled(false);
                    let _ = instance_data.params.output_size_fit.set_enabled(false);
                }
                // Only the Edit and Color pages fit the clip into the timeline
                let _ = instance_data.timeline_scaling.set_enabled(instance_data.plugin.fixed_output_size);
                let _ = instance_data.crop_zoom.set_enabled(instance_data.plugin.fixed_output_size);
                /*if !instance_data.is_fusion_page {
                    let _ = instance_data.params.fusion_start_frame.set_enabled(false);
                }*/

                let params = stab.params.read();
                let fps = params.fps;
                let src_fps = instance_data.source_clip.get_frame_rate().unwrap_or(fps);
                let video_size = params.size;
                let (has_accurate_timestamps, has_offsets, has_gyro) = {
                    let gyro = stab.gyro.read();
                    let md = gyro.file_metadata.read();
                    (md.has_accurate_timestamps, !gyro.get_offsets().is_empty(), !gyro.quaternions.is_empty())
                };

                let mut speed_stretch = 1.0;
                let mut time_adj = 0.0;
                if let Ok(range) = instance_data.source_clip.get_frame_range() {
                    if instance_data.is_fusion_page {
                        time_adj = range.min;
                    }
                    if range.max > 0.0 && !instance_data.is_fusion_page {
                        let duration_at_src_fps = (range.max / src_fps) * 1000.0;
                        speed_stretch = ((params.duration_ms.round() / duration_at_src_fps.round()) * 100.0).floor() / 100.0;
                    }
                }

                // This should cover most cases by default, and for the rest users will use Fusion
                if speed_stretch == 1.01 || speed_stretch == 0.99 || speed_stretch == 1.02 || speed_stretch == 0.98 || speed_stretch == 1.03 || speed_stretch == 0.97 {
                    speed_stretch = 1.0;
                }

                // The host may tell which source frame it renders (Resolve does, retimed and conformed clips included): the
                // timestamps are exact then, whatever the frame rates
                let src_frame = in_args.get_src_frame().ok();

                if !has_gyro {
                    instance_data.plugin.set_status(&mut instance_data.params, "No gyro data in this file", "This file has no motion data (a transcode or an export of the original, or a camera without gyro). Use the original camera file, or open it in Gyroflow to load the motion data from another file.", false);
                } else if (src_fps - fps).abs() > 0.01 && src_frame.is_none() {
                    let status = format!("Timeline fps mismatch! ({fps:.3} clip, {src_fps:.3} timeline)");
                    instance_data.plugin.set_status(&mut instance_data.params, &status, "Timeline frame rate doesn't match the clip frame rate! Use the plugin in Fusion instead", false);
                } else if !has_accurate_timestamps && !has_offsets {
                    instance_data.plugin.set_status(&mut instance_data.params, "Not synced. Open in Gyroflow", "Gyro data is not synced with the video, open the video in Gyroflow and add sync points (eg. by doing autosync)", false);
                } else {
                    instance_data.plugin.set_status(&mut instance_data.params, "OK", "OK", true);
                }

                let mut time = time;
                //let time_adj = if instance_data.is_fusion_page { instance_data.params.fusion_start_frame.get_value().unwrap_or_default() } else { 0.0 };
                time -= time_adj;
                let mut timestamp_us = ((time / src_fps * 1_000_000.0) * speed_stretch).round() as i64;

                // log::info!("fps: {fps:?}, src_fps: {src_fps:?}, speed_stretch: {speed_stretch:.6}, time: {time:?}, timestamp_us: {timestamp_us:?}");

                if (src_fps - fps).abs() > 0.01 {
                    let frame = (time / src_fps) * fps * speed_stretch;
                    timestamp_us = (frame.floor() * (1_000_000.0 / fps)).round() as i64;
                }
                if let Some(frame) = src_frame {
                    timestamp_us = (frame as f64 * (1_000_000.0 / fps)).round() as i64;
                }

                let source_timestamp_us = params.get_source_timestamp_at_ramped_timestamp(timestamp_us);
                drop(params);

                if source_timestamp_us != timestamp_us {
                    time = (source_timestamp_us as f64 / speed_stretch / 1_000_000.0 * src_fps).round();
                    timestamp_us = ((time / src_fps * 1_000_000.0) * speed_stretch).round() as i64;
                    if (src_fps - fps).abs() > 0.01 {
                        let frame = (time / src_fps) * fps * speed_stretch;
                        timestamp_us = (frame.floor() * (1_000_000.0 / fps)).round() as i64;
                    }
                }

                time += time_adj;
                let source_image = if in_args.get_opengl_enabled().unwrap_or_default() {
                    instance_data.source_clip.load_texture(time, None)?
                } else {
                    instance_data.source_clip.get_image(time)?
                };

                let source_rod: RectI = source_image.get_region_of_definition()?;
                // The pixels the host handed: the region of interest asked for in `GetRegionsOfInterest`, which reaches
                // past the timeline for a clip cropped to fill it, if the host gives it
                let source_rect: RectI = source_image.get_bounds().unwrap_or(source_rod);
                let key = [source_rect.x1, source_rect.y1, source_rect.x2, source_rect.y2, source_rod.x1, source_rod.y1, source_rod.x2, source_rod.y2];
                let bounds_differ = key[..4] != key[4..];
                if instance_data.last_logged_source != Some(key) {
                    log::info!("Source bounds: {source_rect:?}, region of definition: {source_rod:?}");
                    instance_data.last_logged_source = Some(key);
                }

                let src_stride = source_image.get_row_bytes()? as usize;
                let out_stride = output_image.get_row_bytes()? as usize;
                let mut src_size = ((source_rect.x2 - source_rect.x1) as usize, (source_rect.y2 - source_rect.y1) as usize, src_stride);
                let mut out_size = ((output_rect.x2 - output_rect.x1) as usize, (output_rect.y2 - output_rect.y1) as usize, out_stride);

                if src_size.2 <= 0 { src_size.2 = src_size.0 * 4 * 4 }; // assuming 32-bit float
                if out_size.2 <= 0 { out_size.2 = out_size.0 * 4 * 4 }; // assuming 32-bit float

                // The clip in the input buffer, turned by the input rotation, and where the stabilized image goes in the output
                // (Vegas draws over the whole output buffer, see below)
                let is_vegas = _plugin_context.get_host().get_name().as_deref().ok() == Some("com.vegascreativesoftware.vegas");
                let input_rotation = instance_data.params.get_f64_at_time(Params::InputRotation, TimeType::Frame(time)).unwrap_or_default();
                // The frame the output has the shape of: the timeline on the Edit and Color pages, the buffer elsewhere
                let timeline_size = instance_data.timeline_size();
                let frame_size = timeline_size.unwrap_or((out_size.0, out_size.1));
                let aspect = |s: (usize, usize)| s.0 as f64 / s.1.max(1) as f64;
                // A render in a buffer of another shape than the timeline's is a thumbnail of the clip
                let is_thumbnail = timeline_size.is_some_and(|t| (aspect((out_size.0, out_size.1)) / aspect(t) - 1.0).abs() > 0.02);
                let keep_clip_frame = !is_vegas && !is_thumbnail && instance_data.plugin.keep_clip_frame(&instance_data.params, video_size, input_rotation, frame_size);
                // How Resolve fitted the clip into the timeline it hands on the Edit and Color pages. Its own size is in
                // full resolution pixels, and the buffer is scaled down at a lower render resolution
                let src_scale = source_image.get_render_scale().map(|x| (x.x as f64, x.y as f64)).unwrap_or((1.0, 1.0));
                let full_src_size = ((src_size.0 as f64 / src_scale.0.max(0.01)).round() as usize, (src_size.1 as f64 / src_scale.1.max(0.01)).round() as usize);
                let (scaling, native_size) = instance_data.scaling(full_src_size);
                let native_size = native_size.map(|x| ((x.0 as f64 * src_scale.0).round() as usize, (x.1 as f64 * src_scale.1).round() as usize));
                // Where the clip is, worked out in the timeline frame (the region of definition), then in the buffer
                let rod_size = ((source_rod.x2 - source_rod.x1).max(1) as usize, (source_rod.y2 - source_rod.y1).max(1) as usize);
                let mut geometry = GyroflowPluginBase::render_geometry_scaled(video_size, input_rotation, rod_size, (out_size.0, out_size.1), instance_data.is_fusion_page || is_thumbnail, keep_clip_frame, true, scaling, native_size);
                if bounds_differ {
                    let (x, y) = (geometry.src_rect.0 as isize, geometry.src_rect.1 as isize);
                    geometry.src_rect.0 = (x + (source_rod.x1 - source_rect.x1) as isize) as usize;
                    geometry.src_rect.1 = (y + (source_rod.y1 - source_rect.y1) as isize) as usize;
                }
                // The zoom keeps the output inside the part of the clip the host handed: cropped to fill the timeline,
                // the clip reaches past the buffer, and a frame moved out there would show black where Gyroflow shows
                // footage, as Resolve doesn't hand more of it (see `GetRegionsOfInterest`)
                if !is_thumbnail && instance_data.plugin.fixed_output_size {
                    let window = if matches!(scaling, HostScaling::Fill | HostScaling::CenterCrop) {
                        let (x, y, w, h) = (geometry.src_rect.0 as isize as f64, geometry.src_rect.1 as isize as f64, geometry.src_rect.2.max(1) as f64, geometry.src_rect.3.max(1) as f64);
                        let (bw, bh) = (src_size.0 as f64, src_size.1 as f64);
                        let x0 = ((0.0 - x) / w).clamp(0.0, 1.0);
                        let x1 = ((bw - x) / w).clamp(0.0, 1.0);
                        // Bottom up in the buffer, top down in the frame
                        let y1 = 1.0 - ((0.0 - y) / h).clamp(0.0, 1.0);
                        let y0 = 1.0 - ((bh - y) / h).clamp(0.0, 1.0);
                        // From the whole clip at 0 to the part handed at 100 (the slider moves in steps of a percent)
                        let amount = (instance_data.crop_zoom.get_value().unwrap_or(100.0) / 100.0).clamp(0.0, 1.0);
                        let amount = (amount * 100.0).round() / 100.0;
                        let (x0, y0, x1, y1) = (x0 * amount, y0 * amount, 1.0 - (1.0 - x1) * amount, 1.0 - (1.0 - y1) * amount);
                        let w = if GyroflowPluginBase::is_quarter_turn(geometry.input_rotation) { [y0, x0, y1, x1] } else { [x0, y0, x1, y1] };
                        (w[0] > 0.001 || w[1] > 0.001 || w[2] < 0.999 || w[3] < 0.999).then_some(w)
                    } else {
                        None
                    };
                    let current = stab.params.read().source_window;
                    let differs = match (current, window) {
                        (Some(a), Some(b)) => a.iter().zip(b.iter()).any(|(a, b)| (a - b).abs() > 0.002),
                        (None, None) => false,
                        _ => true,
                    };
                    if differs {
                        log::info!("Source window: {window:?}");
                        stab.params.write().source_window = window;
                        stab.invalidate_blocking_zooming();
                    }
                }
                if is_thumbnail {
                    // The thumbnail is the clip: the stabilized image, of the timeline's shape, goes in it with bars
                    let r = GyroflowPluginBase::clip_rect_in((out_size.0, out_size.1), frame_size, HostScaling::Fit, frame_size);
                    geometry.out_rect = Some((r.0.max(0) as usize, r.1.max(0) as usize, r.2 as usize, r.3 as usize));
                }
                // The output size has the aspect of what it's drawn into
                let output_size = if is_vegas {
                    (instance_data.params.get_f64(Params::OutputWidth).unwrap_or_default() as usize, instance_data.params.get_f64(Params::OutputHeight).unwrap_or_default() as usize)
                } else if keep_clip_frame && geometry.out_rect.is_none() {
                    // The clip covers the whole timeline, cropped to fill it
                    frame_size
                } else {
                    instance_data.plugin.output_size_for(&instance_data.params, video_size, geometry.input_rotation, frame_size)
                };
                GyroflowPluginBaseInstance::ensure_output_aspect(&stab, output_size);
                let src_rect = geometry.src_rect;
                let mut out_rect = geometry.out_rect;

                let out_scale = output_image.get_render_scale()?;
                if (out_scale.x != 1.0 || out_scale.y != 1.0) && !in_args.get_opengl_enabled().unwrap_or_default() {
                    // log::debug!("out_scale: {:?}", out_scale);
                    let w = (out_size.0 as f64 * out_scale.x as f64).round() as usize;
                    let h = (out_size.1 as f64 * out_scale.y as f64).round() as usize;
                    if out_size.1 > h {
                        // The image is in the scaled part of the buffer, the rect it's drawn into scales with it
                        let (rx, ry, rw, rh) = out_rect.unwrap_or((0, 0, out_size.0, out_size.1));
                        let sx = w as f64 / out_size.0 as f64;
                        let sy = h as f64 / out_size.1 as f64;
                        out_rect = Some((
                            (rx as f64 * sx).round() as usize,
                            out_size.1 - h + (ry as f64 * sy).round() as usize, // because the coordinates are inverted
                            (rw as f64 * sx).round() as usize,
                            (rh as f64 * sy).round() as usize
                        ));
                    }
                }

                if is_vegas {
                    out_rect = None;
                }

                let input_rotation = Some(geometry.kernel_rotation as f32);

                // log::debug!("src_size: {src_size:?} | src_rect: {src_rect:?}");
                // log::debug!("out_size: {out_size:?} | out_rect: {out_rect:?}");

                let buffers =
                    if in_args.get_opencl_enabled().unwrap_or_default() {
                        use std::ffi::c_void;
                        let queue = in_args.get_opencl_command_queue()? as *mut c_void;
                        Some((
                            BufferSource::OpenCL { texture: source_image.get_data()? as *mut c_void, queue },
                            BufferSource::OpenCL { texture: output_image.get_data()? as *mut c_void, queue },
                            false
                        ))
                    } else if in_args.get_metal_enabled().unwrap_or_default() {
                        #[cfg(not(any(target_os = "macos", target_os = "ios")))]
                        { None }
                        #[cfg(any(target_os = "macos", target_os = "ios"))]
                        {
                            log::info!("metal: src_size: {src_size:?} | {src_stride}, out_size: {out_size:?} | {out_stride}");
                            instance_data.plugin.disable_opencl();
                            let command_queue = in_args.get_metal_command_queue()? as *mut std::ffi::c_void;

                            Some((
                                BufferSource::MetalBuffer { buffer: source_image.get_data()? as *mut std::ffi::c_void, command_queue },
                                BufferSource::MetalBuffer { buffer: output_image.get_data()? as *mut std::ffi::c_void, command_queue },
                                instance_data.is_fusion_page
                            ))
                        }
                    } else if in_args.get_cuda_enabled().unwrap_or_default() {
                        #[cfg(not(any(target_os = "windows", target_os = "linux")))]
                        { None }
                        #[cfg(any(target_os = "windows", target_os = "linux"))]
                        {
                            instance_data.plugin.disable_opencl();
                            Some((
                                BufferSource::CUDABuffer { buffer: source_image.get_data()? as *mut std::ffi::c_void },
                                BufferSource::CUDABuffer { buffer: output_image.get_data()? as *mut std::ffi::c_void },
                                true
                            ))
                        }
                    } else if in_args.get_opengl_enabled().unwrap_or_default() {
                        log::info!("OpenGL: src_size: {src_size:?} | {src_stride}, out_size: {out_size:?} | {out_stride}");
                        let texture = source_image.get_opengl_texture_index()? as u32;
                        let out_texture = output_image.get_opengl_texture_index()? as u32;
                        let mut src_size = src_size;
                        let mut out_size = out_size;
                        src_size.2 = src_size.0 * 4 * (source_image.get_pixel_depth()?.bits() / 8);
                        out_size.2 = out_size.0 * 4 * (output_image.get_pixel_depth()?.bits() / 8);

                        log::info!("OpenGL in: {texture}, out: {out_texture} src_size: {src_size:?}, out_size: {out_size:?}, in_rect: {src_rect:?}, out_rect: {out_rect:?}");
                        Some((
                            BufferSource::OpenGL { texture: texture, context: std::ptr::null_mut() },
                            BufferSource::OpenGL { texture: out_texture, context: std::ptr::null_mut() },
                            true
                        ))
                    } else {
                        log::info!("CPU: src_size: {src_size:?} | {src_stride}, out_size: {out_size:?} | {out_stride}");
                        use std::slice::from_raw_parts_mut;
                        let src_buf = unsafe { match source_image.get_pixel_depth()? {
                            BitDepth::None  => { return FAILED; }
                            BitDepth::Byte  => { let b = source_image.get_descriptor::<RGBAColourB>()?; let mut b = b.data(); from_raw_parts_mut(b.ptr_mut(0), b.bytes()) },
                            BitDepth::Short => { let b = source_image.get_descriptor::<RGBAColourS>()?; let mut b = b.data(); from_raw_parts_mut(b.ptr_mut(0), b.bytes()) },
                            BitDepth::Half  => { let b = source_image.get_descriptor::<RGBAColourS>()?; let mut b = b.data(); from_raw_parts_mut(b.ptr_mut(0), b.bytes()) },
                            BitDepth::Float => { let b = source_image.get_descriptor::<RGBAColourF>()?; let mut b = b.data(); from_raw_parts_mut(b.ptr_mut(0), b.bytes()) }
                        } };
                        let dst_buf = unsafe { match output_image.get_pixel_depth()? {
                            BitDepth::None  => { return FAILED; }
                            BitDepth::Byte  => { let b = output_image.get_descriptor::<RGBAColourB>()?; let mut b = b.data(); from_raw_parts_mut(b.ptr_mut(0), b.bytes()) },
                            BitDepth::Short => { let b = output_image.get_descriptor::<RGBAColourS>()?; let mut b = b.data(); from_raw_parts_mut(b.ptr_mut(0), b.bytes()) },
                            BitDepth::Half  => { let b = output_image.get_descriptor::<RGBAColourS>()?; let mut b = b.data(); from_raw_parts_mut(b.ptr_mut(0), b.bytes()) },
                            BitDepth::Float => { let b = output_image.get_descriptor::<RGBAColourF>()?; let mut b = b.data(); from_raw_parts_mut(b.ptr_mut(0), b.bytes()) }
                        } };
                        Some((
                            BufferSource::Cpu { buffer: src_buf },
                            BufferSource::Cpu { buffer: dst_buf },
                            false
                        ))
                    };

                if effect.abort()? { return FAILED; }

                if let Some(buffers) = buffers {
                    let mut buffers = Buffers {
                        input:  BufferDescription { size: src_size, rect: Some(src_rect), data: buffers.0, rotation: input_rotation, texture_copy: buffers.2 },
                        output: BufferDescription { size: out_size, rect: out_rect,       data: buffers.1, rotation: None,           texture_copy: buffers.2 }
                    };

                    let processed = match output_image.get_pixel_depth()? {
                        BitDepth::None  => { return FAILED; },
                        BitDepth::Byte  => stab.process_pixels::<RGBA8>  (timestamp_us, None, &mut buffers),
                        BitDepth::Short => stab.process_pixels::<RGBA16> (timestamp_us, None, &mut buffers),
                        BitDepth::Half  => stab.process_pixels::<RGBAf16>(timestamp_us, None, &mut buffers),
                        BitDepth::Float => stab.process_pixels::<RGBAf>  (timestamp_us, None, &mut buffers)
                    };
                    match processed {
                        Ok(_) => {
                            // log::info!("Rendered | {}x{} in {:.2}ms: {:?}", src_size.0, src_size.1, _time.elapsed().as_micros() as f64 / 1000.0, _);
                            OK
                        },
                        Err(e) => {
                            log::warn!("Failed to render: {e:?}");
                            FAILED
                        }
                    }
                } else {
                    FAILED
                }
            }

            CreateInstance(ref mut effect) => {
                let param_set = effect.parameter_set()?;
                // let mut effect_props: EffectInstance = effect.properties()?;

                let source_clip = effect.get_simple_input_clip()?;
                let output_clip = effect.get_output_clip()?;

                let mut instance_data = InstanceData {
                    source_clip,
                    output_clip,
                    supports_output_size: true,
                    is_fusion_page: false,
                    file_path: None,
                    timeline_scaling:         param_set.parameter("TimelineScaling")?,
                    crop_zoom:                param_set.parameter("CropZoom")?,
                    src_file_path:            None,
                    resolve_scaling:          Arc::new(Mutex::new(None)),
                    resolve_scaling_pending:  Arc::new(AtomicBool::new(false)),
                    resolve_scaling_asked_for: (0, 0),
                    last_logged_source:       None,
                    params: ParamHandler {
                        instance_id:              param_set.parameter("InstanceId")?,
                        project_data:             param_set.parameter("ProjectData")?,
                        embedded_lens:            param_set.parameter("EmbeddedLensProfile")?,
                        embedded_preset:          param_set.parameter("EmbeddedPreset")?,
                        project_path:             param_set.parameter("ProjectPath")?,
                        disable_stretch:          param_set.parameter("DisableStretch")?,
                        status:                   param_set.parameter("Status")?,
                        open_in_gyroflow:         param_set.parameter("OpenGyroflow")?,
                        reload_project:           param_set.parameter("ReloadProject")?,
                        toggle_overview:          param_set.parameter("ToggleOverview")?,
                        dont_draw_outside:        param_set.parameter("DontDrawOutside")?,
                        include_project_data:     param_set.parameter("IncludeProjectData")?,
                        input_rotation:           param_set.parameter("InputRotation")?,
                        use_gyroflows_keyframes:  param_set.parameter("UseGyroflowsKeyframes")?,
                        fov:                      param_set.parameter("Fov")?,
                        smoothness:               param_set.parameter("Smoothness")?,
                        zoom_limit:               param_set.parameter("ZoomLimit")?,
                        lens_correction_strength: param_set.parameter("LensCorrectionStrength")?,
                        horizon_lock_amount:      param_set.parameter("HorizonLockAmount")?,
                        horizon_lock_roll:        param_set.parameter("HorizonLockRoll")?,
                        video_speed:              param_set.parameter("VideoSpeed")?,
                        //positionx:                param_set.parameter("PositionX")?,
                        //positiony:                param_set.parameter("PositionY")?,
                        additional_pitch:         param_set.parameter("AdditionalPitch")?,
                        additional_yaw:           param_set.parameter("AdditionalYaw")?,
                        rotation:                 param_set.parameter("Rotation")?,
                        output_width:             param_set.parameter("OutputWidth")?,
                        output_height:            param_set.parameter("OutputHeight")?,
                        output_swap:              param_set.parameter("OutputSizeSwap")?,
                        output_size_fit:          param_set.parameter("OutputSizeToTimeline")?,
                        interpolation:            param_set.parameter("Interpolation")?,
                        integration_method:       param_set.parameter("IntegrationMethod")?,

                        loaded_project:           param_set.parameter("LoadedProject")?,
                        loaded_lens:              param_set.parameter("LoadedLens")?,
                        loaded_preset:            param_set.parameter("LoadedPreset")?,

                        //fusion_start_frame:       param_set.parameter("FusionStartFrame")?,

                        fields: Default::default(),
                    },
                    plugin: GyroflowPluginBaseInstance {
                        managers:                    LruCache::new(std::num::NonZeroUsize::new(20).unwrap()),
                        original_output_size:        (0, 0),
                        original_video_size:         (0, 0),
                        timeline_size:               (0, 0),
                        num_frames:                  0,
                        fps:                         0.0,
                        reload_values_from_project:  false,
                        keep_adjustments:            false,
                        ever_changed:                false,
                        opencl_disabled:             false,
                        cache_keyframes_every_frame: true,
                        framebuffer_inverted:        true,
                        anamorphic_adjust_size:      true,
                        fixed_output_size:           false,
                        last_out_size:               (0, 0),
                        has_motion:                  false,
                        keyframable_params: Arc::new(RwLock::new(KeyframableParams {
                            use_gyroflows_keyframes: param_set.parameter::<Bool>("UseGyroflowsKeyframes")?.get_value()?,
                            cached_keyframes:        KeyframeManager::default()
                        })),
                    },
                    current_file_info:         Arc::new(Mutex::new(None)),
                    current_file_info_pending: Arc::new(AtomicBool::new(false)),
                };
                let mut instance_id = instance_data.params.get_string(Params::InstanceId).unwrap_or_default();
                instance_data.plugin.initialize_instance_id(&mut instance_id);
                let _ = instance_data.params.set_string(Params::InstanceId, &instance_id);

                let props: EffectInstance = effect.properties()?;
                if matches!(props.get_resolve_page().as_deref(), Ok("Edit") | Ok("Color")) {
                    instance_data.supports_output_size = false;
                    // The output buffer is the timeline
                    instance_data.plugin.fixed_output_size = true;
                }
                if matches!(props.get_resolve_page().as_deref(), Ok("Fusion")) {
                    instance_data.is_fusion_page = true;
                }
                if let Ok(path) = props.get_src_file_path() {
                    if !path.is_empty() {
                        instance_data.file_path = Some(path.clone());
                    }
                }

                effect.set_instance_data(instance_data)?;

                OK
            }
            InstanceChanged(ref mut effect, ref mut in_args) => {
                let instance_data: &mut InstanceData = effect.get_instance_data()?;
                if in_args.get_name()? == "LoadCurrent" {
                    CurrentFileInfo::query(instance_data.current_file_info.clone(), instance_data.current_file_info_pending.clone());
                }
                if in_args.get_name()? == "CropZoom" {
                    // The next render sets the zoom's source window from it
                    return OK;
                }
                if in_args.get_name()? == "TimelineScaling" {
                    // Ask Resolve again when set back to "Auto": its setting may have changed meanwhile
                    instance_data.resolve_scaling_asked_for = (0, 0);
                    return OK;
                }
                if in_args.get_name()? == "Source" || in_args.get_name()? == "Output" || in_args.get_name()? == "ResolveUseAlphaForTrackCompositing" {
                    log::info!("InstanceChanged {:?} {:?}", in_args.get_name()?, in_args.get_change_reason()?);
                    return OK;
                }

                if let Ok(param) = std::str::FromStr::from_str(in_args.get_name()?.as_str()) {
                    if param == Params::OutputSizeToTimeline {
                        let rect = instance_data.source_clip.get_region_of_definition(0.0)?;
                        instance_data.plugin.timeline_size = ((rect.x2 - rect.x1) as usize, (rect.y2 - rect.y1) as usize);
                    }

                    instance_data.plugin.param_changed(&mut instance_data.params, &self.gyroflow_plugin.manager_cache, param, in_args.get_change_reason()? == Change::UserEdited).map_err(|e| {
                        log::error!("param_changed error: {e:?}");
                        Error::InvalidAction
                    })?;
                } else {
                    log::error!("Unknown param name: {:?}", in_args.get_name()?);
                }

                OK
            }

            GetRegionsOfInterest(ref mut effect, ref in_args, ref mut out_args) => {
                let mut roi = in_args.get_region_of_interest()?;
                let instance_data = effect.get_instance_data::<InstanceData>()?;
                // A clip cropped to fill the timeline: ask for all of it, past the timeline's edges, for the stabilization
                // to move the frame into (`Render` takes what the host gives)
                if let Some(timeline) = instance_data.timeline_size() {
                    let (scaling, native_size) = instance_data.scaling(timeline);
                    if matches!(scaling, HostScaling::Fill | HostScaling::CenterCrop) {
                        let rod = instance_data.source_clip.get_region_of_definition(0.0)?;
                        if let Some(stab) = instance_data.plugin.managers.iter().next().map(|x| x.1.clone()) {
                            let video_size = stab.params.read().size;
                            let input_rotation = instance_data.params.get_f64(Params::InputRotation).unwrap_or_default();
                            let clip = GyroflowPluginBase::rotated_size(video_size, input_rotation);
                            let native = native_size.map(|x| GyroflowPluginBase::rotated_size(x, input_rotation)).unwrap_or(clip);
                            let r = GyroflowPluginBase::clip_rect_in(timeline, clip, scaling, native);
                            roi.x1 = roi.x1.min(rod.x1 + r.0 as f64);
                            roi.y1 = roi.y1.min(rod.y1 + r.1 as f64);
                            roi.x2 = roi.x2.max(rod.x1 + (r.0 + r.2) as f64);
                            roi.y2 = roi.y2.max(rod.y1 + (r.1 + r.3) as f64);
                        }
                    }
                }
                out_args.set_raw(image_clip_prop_roi!(clip_source!()), &roi)?;
                OK
            }

            GetRegionOfDefinition(ref mut effect, ref in_args, ref mut out_args) => {
                let time = in_args.get_time()?;
                let instance_data = effect.get_instance_data::<InstanceData>()?;
                let rod = instance_data.source_clip.get_region_of_definition(time)?;
                let mut out_rod = rod;
                if instance_data.plugin.fixed_output_size {
                    // The Edit and Color pages draw the effect into the timeline frame, and a region of a size of its own (the
                    // Output size, which stays the project's export size when the timeline changes) gets scaled into it,
                    // out of its aspect when the timeline's differs. The output is the timeline, as the input is
                    out_args.set_effect_region_of_definition(out_rod)?;
                    return OK;
                }
                if instance_data.plugin.original_output_size != (0, 0) && !instance_data.params.get_bool_at_time(Params::DontDrawOutside, TimeType::Frame(time)).unwrap() { // TODO: unwrap
                    out_rod.x2 = instance_data.plugin.original_output_size.0 as f64;
                    out_rod.y2 = instance_data.plugin.original_output_size.1 as f64;
                }
                if let Ok(ow) = instance_data.params.get_f64(Params::OutputWidth)  { out_rod.x2 = ow; }
                if let Ok(oh) = instance_data.params.get_f64(Params::OutputHeight) { out_rod.y2 = oh; }
                out_args.set_effect_region_of_definition(out_rod)?;

                OK
            }

            DestroyInstance(ref mut effect) => {
                effect.get_instance_data::<InstanceData>()?.plugin.clear_stab(&self.gyroflow_plugin.manager_cache);
                OK
            },
            PurgeCaches(ref mut effect) => {
                effect.get_instance_data::<InstanceData>()?.plugin.clear_stab(&self.gyroflow_plugin.manager_cache);
                OK
            },

            DescribeInContext(ref mut effect, ref _in_args) => {
                let mut output_clip = effect.new_output_clip()?;
                output_clip.set_supported_components(&[ImageComponent::RGBA])?;

                let mut input_clip = effect.new_simple_input_clip()?;
                input_clip.set_supported_components(&[ImageComponent::RGBA])?;

                let mut param_set = effect.parameter_set()?;

                fn define_param(param_set: &mut ParamSetHandle, x: ParameterType, group: Option<&'static str>) -> Result<Int> {
                    match x {
                        ParameterType::HiddenString { id } => {
                            let mut param = param_set.param_define_string(id)?;
                            let _ = param.set_script_name(id);
                            param.set_secret(true)?;
                            if let Some(group) = group { param.set_parent(group)?; }
                        }
                        ParameterType::Button { id, label, hint } => {
                            if id == "CreateCamera" { return OK; }
                            if id == "LoadCurrent" && !CurrentFileInfo::is_available() {
                                return OK;
                            }
                            let mut param = param_set.param_define_button(id)?;
                            let _ = param.set_script_name(id);
                            param.set_label(label)?;
                            param.set_hint(hint)?;
                            if let Some(group) = group { param.set_parent(group)?; }
                        }
                        ParameterType::TextBox { id, label, hint } => {
                            let mut param = param_set.param_define_string(id)?;
                            let _ = param.set_script_name(id);
                            param.set_string_type(ParamStringType::SingleLine)?;
                            param.set_label(label)?;
                            param.set_hint(hint)?;
                            if let Some(group) = group { param.set_parent(group)?; }
                        }
                        ParameterType::Text { id, label, hint } => {
                            let mut param = param_set.param_define_string(id)?;
                            param.set_string_type(ParamStringType::SingleLine)?;
                            param.set_label(label)?;
                            param.set_hint(hint)?;
                            //param.set_enabled(false)?;
                            if let Some(group) = group { param.set_parent(group)?; }
                        }
                        ParameterType::Slider { id, label, hint, min, max, default } => {
                            let mut param = param_set.param_define_double(id)?;
                            param.set_default(default)?;
                            param.set_display_min(min)?;
                            param.set_display_max(max)?;
                            param.set_label(label)?;
                            param.set_hint(hint)?;
                            let _ = param.set_script_name(id);
                            if let Some(group) = group { param.set_parent(group)?; }
                        }
                        ParameterType::Checkbox { id, label, hint, default } => {
                            if id == "StabilizationSpeedRamp" { return OK; }
                            let mut param = param_set.param_define_boolean(id)?;
                            param.set_label(label)?;
                            param.set_hint(hint)?;
                            param.set_default(default)?;
                            let _ = param.set_script_name(id);
                            if let Some(group) = group { param.set_parent(group)?; }
                        }
                        ParameterType::Select { id, label, hint, options, default } => {
                            let mut param = param_set.param_define_choice(id)?;
                            param.set_label(label)?;
                            param.set_hint(hint)?;
                            param.set_default(options.iter().position(|x| *x == default).unwrap_or(0) as i32)?;
                            param.set_choices(&options)?;
                            let _ = param.set_script_name(id);
                            if let Some(group) = group { param.set_parent(group)?; }
                        }
                        ParameterType::Group { id, label, parameters, opened } => {
                            let mut param = param_set.param_define_group(id)?;
                            param.set_label(label)?;
                            param.set_group_open(opened)?;
                            if let Some(group) = group { param.set_parent(group)?; }

                            for x in parameters {
                                define_param(param_set, x, Some(id))?;
                            }
                        }
                    }
                    OK
                }

                for param in GyroflowPluginBase::get_param_definitions() {
                    define_param(&mut param_set, param, None)?;
                }
                define_param(&mut param_set, ParameterType::Select {
                    id: "TimelineScaling",
                    label: "Timeline scaling",
                    hint: "How Resolve fits this clip into a timeline of another aspect ratio, on the Edit and Color pages. Auto reads it from Resolve (the clip's Scaling in the Inspector, or the timeline's \"Mismatched resolution\" setting), which needs Resolve Studio with \"External scripting using\" set to \"Local\". Pick the setting here if it isn't detected. Set it back to Auto after changing the setting in Resolve.",
                    options: vec!["Auto", "Scale entire image to fit", "Scale full frame with crop", "Center crop with no resizing", "Stretch frame to all corners"],
                    default: "Auto"
                }, None)?;
                define_param(&mut param_set, ParameterType::Slider {
                    id: "CropZoom",
                    label: "Zoom to avoid black (crop)",
                    hint: "With the clip cropped to fill the timeline (\"Scale full frame with crop\" or \"Center crop\"), Resolve hands only the part the timeline shows, and the stabilization can move the frame past it into black. 100 zooms enough to stay inside that part, 0 zooms as in the Gyroflow app (black on fast moves). It follows the project's zoom setting, dynamic or static.",
                    min: 0.0, max: 100.0, default: 100.0
                }, None)?;

                param_set
                    .param_define_page("Main")?
                    .set_children(&[
                        "ProjectGroup",
                        "AdjustGroup",
                        "KeyframesGroup",
                        "ToggleOverview", "DontDrawOutside", "TimelineScaling", "CropZoom", "IncludeProjectData"
                    ])?;

                OK
            }

            OpenGLContextAttached(ref mut _effect) => { self.gyroflow_plugin.initialize_gpu_context();   OK },
            OpenGLContextDetached(ref mut _effect) => { self.gyroflow_plugin.deinitialize_gpu_context(); OK },

            Describe(ref mut effect) => {
                let supports_opencl = _plugin_context.get_host().get_opencl_render_supported().unwrap_or_default() == "true";
                let supports_opengl = _plugin_context.get_host().get_opengl_render_supported().unwrap_or_default() == "true";
                let supports_cuda   = _plugin_context.get_host().get_cuda_render_supported().unwrap_or_default() == "true";
                let supports_metal  = _plugin_context.get_host().get_metal_render_supported().unwrap_or_default() == "true";

                log::info!("Host name: {:?}", _plugin_context.get_host().get_name());
                log::info!("Host version: {:?}", _plugin_context.get_host().get_version_label());
                log::info!("Host supports OpenGL: {:?}", supports_opengl);
                log::info!("Host supports OpenCL: {:?}", supports_opencl);
                log::info!("Host supports CUDA: {:?}", supports_cuda);
                log::info!("Host supports Metal: {:?}", supports_metal);
                if !supports_opencl && !supports_opengl {
                    unsafe { std::env::set_var("NO_OPENCL", "1") };
                }
                if _plugin_context.get_host().get_name().as_deref().ok() == Some("com.vegascreativesoftware.vegas") {
                    unsafe { std::env::set_var("NO_OPENCL", "1") };
                }

                let mut effect_properties: EffectDescriptor = effect.properties()?;
                effect_properties.set_grouping("Warp")?;

                effect_properties.set_label("Gyroflow")?;
                effect_properties.set_short_label("Gyroflow")?;
                effect_properties.set_long_label("Gyroflow")?;

                effect_properties.set_supported_pixel_depths(&[BitDepth::Byte, BitDepth::Short, BitDepth::Float])?;
                effect_properties.set_supported_contexts(&[ImageEffectContext::Filter])?;
                effect_properties.set_supports_tiles(false)?;

                effect_properties.set_single_instance(false)?;
                effect_properties.set_host_frame_threading(false)?;
                effect_properties.set_render_thread_safety(ImageEffectRender::FullySafe)?;
                effect_properties.set_supports_multi_resolution(true)?;
                effect_properties.set_temporal_clip_access(true)?;

                if supports_opengl && !supports_opencl && !supports_cuda && !supports_metal {
                    // We'll initialize the devices in OpenGLContextAttached
                    let _ = effect_properties.set_opengl_render_supported("true");
                    return OK;
                }

                let opencl_devices = gyroflow_plugin_base::opencl::OclWrapper::list_devices();
                let wgpu_devices = std::thread::spawn(|| gyroflow_plugin_base::wgpu::WgpuWrapper::list_devices()).join().unwrap();
                if !opencl_devices.is_empty() {
                    let _ = effect_properties.set_opencl_render_supported("true");
                    let _ = effect_properties.set_opengl_render_supported("true");
                }

                let _has_metal  = wgpu_devices.iter().any(|x| x.contains("(Metal)"));
                let _has_vulkan = wgpu_devices.iter().any(|x| x.contains("(Vulkan)"));
                let _has_dx12   = wgpu_devices.iter().any(|x| x.contains("(Dx12)"));

                #[cfg(target_os = "macos")]
                if !wgpu_devices.iter().any(|x| x.to_ascii_lowercase().contains("apple m")) {
                    unsafe {
                        std::env::set_var("NO_METAL", "1");
                        std::env::set_var("NO_WGPU", "1");
                    }
                }

                #[cfg(any(target_os = "macos", target_os = "ios"))]
                if _has_metal && std::env::var("NO_METAL").unwrap_or_default().is_empty() { let _ = effect_properties.set_metal_render_supported("true"); }
                #[cfg(any(target_os = "windows", target_os = "linux"))]
                if _has_vulkan || _has_dx12 { let _ = effect_properties.set_cuda_render_supported("true"); }

                OK
            }

            Load => {
				self.gyroflow_plugin.initialize_log("openfx");
                OK
            },

            _ => REPLY_DEFAULT,
        }
    }
}

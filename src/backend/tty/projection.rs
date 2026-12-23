//! Temporary projection belongs to the physical connectors, never to the saved layout.
use conchy_ipc::ProjectionMode;
use smithay::backend::renderer::element::utils::{
    CropRenderElement, Relocate, RelocateRenderElement, RescaleRenderElement,
};
use smithay::utils::{Physical, Rectangle, Size};

use super::*;

pub(super) struct Projection {
    source: String,
    target: String,
    mode: ProjectionMode,
    // Invalidated by a new selection, disconnect, or successful presentation.
    pub(super) first_frame: Option<Rc<()>>,
}

impl Projection {
    pub(super) fn contains(&self, name: &str) -> bool {
        name == self.source || name == self.target
    }

    pub(super) fn disabled(&self, name: &str) -> bool {
        (self.mode == ProjectionMode::External && name == self.source)
            || (self.mode == ProjectionMode::Internal && name == self.target)
    }

    pub(super) fn mirrors(&self, name: &str) -> bool {
        self.mode == ProjectionMode::Mirror && self.target == name
    }
}

// Keep the physical mode alive without advertising a second logical desktop.
pub(super) struct Mirror {
    pub(super) source: Output,
    sink: Output,
    pub(super) pending: bool,
    pub(super) dirty: bool,
}

fn fit(src: Size<i32, Physical>, dst: Size<i32, Physical>) -> (f64, (i32, i32)) {
    let factor = (dst.w as f64 / src.w as f64).min(dst.h as f64 / src.h as f64);
    let offset = |a: i32, b: i32| (b - (a as f64 * factor).round() as i32) / 2;
    (factor, (offset(src.w, dst.w), offset(src.h, dst.h)))
}

impl Tty {
    pub fn project(
        &mut self,
        niri: &mut Niri,
        source: String,
        target: String,
        mode: ProjectionMode,
    ) -> Result<(), String> {
        if !self.session.is_active() || niri.is_locked() || niri.is_lid_closed {
            return Err("Open and unlock the laptop first".into());
        }
        let outputs = self.ipc_outputs.lock().unwrap();
        let connected = |name: &str| {
            outputs
                .values()
                .any(|o| o.name == name && !o.modes.is_empty())
        };
        if !is_laptop_panel(&source)
            || is_laptop_panel(&target)
            || !connected(&source)
            || !connected(&target)
        {
            return Err("Expected a connected panel and external display".into());
        }
        drop(outputs);
        if self
            .projection
            .as_ref()
            .is_some_and(|p| p.source == source && p.target == target && p.mode == mode)
        {
            return Ok(());
        }
        // Bring both up before disabling either one. Also restore a previous
        // mirror through a fresh wl_output, so stale layer surfaces cannot follow it.
        self.projection = None;
        self.on_output_config_changed(niri);
        let get = |name: &str| {
            niri.output_by_name_match(name)
                .cloned()
                .ok_or_else(|| format!("{name} unavailable"))
        };
        let src = get(&source)?;
        let dst = get(&target)?;
        match mode {
            ProjectionMode::Extend => return Ok(()),
            ProjectionMode::Mirror => {
                let state = dst.user_data().get::<TtyOutputState>().unwrap();
                let device = self.devices.get_mut(&state.node).ok_or("Missing GPU")?;
                let surface = device.surfaces.get_mut(&state.crtc).ok_or("Missing CRTC")?;
                if surface.last_blend.flatten().is_some()
                    || dst.current_transform() != Transform::Normal
                {
                    return Err("Mirroring requires an unrotated SDR destination".into());
                }
                surface.compositor.clear().map_err(|e| e.to_string())?;
                surface.compositor.reset_buffers();
                niri.remove_output(&dst);
                surface.mirror = Some(Mirror {
                    source: src.clone(),
                    sink: dst.clone(),
                    pending: false,
                    dirty: false,
                });
                niri.queue_redraw(&src);
            }
            _ => (),
        }
        let first_frame = if mode == ProjectionMode::External
            && niri
                .output_state
                .get(&dst)
                .is_some_and(|s| s.last_drm_sequence.is_none())
        {
            // A bad modeset must not strand the user without a laptop screen.
            let marker = Rc::new(());
            let weak = Rc::downgrade(&marker);
            niri.event_loop
                .insert_source(
                    Timer::from_duration(Duration::from_secs(15)),
                    move |_, _, state| {
                        if weak.upgrade().is_some() {
                            let tty = state.backend.tty();
                            tty.projection = None;
                            tty.on_output_config_changed(&mut state.niri);
                        }
                        TimeoutAction::Drop
                    },
                )
                .map_err(|e| e.to_string())?;
            niri.queue_redraw(&dst);
            Some(marker)
        } else {
            None
        };
        self.projection = Some(Projection {
            first_frame,
            source,
            target,
            mode,
        });
        self.on_output_config_changed(niri);
        Ok(())
    }

    pub(super) fn render_mirror(&mut self, niri: &mut Niri, output: &Output, time: Duration) {
        let Some(p) = &self.projection else { return };
        if p.mode != ProjectionMode::Mirror || output.name() != p.source {
            return;
        }
        for device in self.devices.values_mut() {
            if !device.drm.is_active() {
                continue;
            }
            for surface in device.surfaces.values_mut() {
                let Some(m) = &mut surface.mirror else {
                    continue;
                };
                let drm = &mut surface.compositor;
                if niri.is_locked() {
                    if let Err(e) = drm.clear() {
                        warn!("Failed to blank mirror: {e:?}");
                    }
                    m.pending = false;
                    m.dirty = false;
                    return;
                }
                if m.pending {
                    m.dirty = true;
                    return;
                }
                let mut draw = || -> anyhow::Result<()> {
                    let mut renderer = self.gpu_manager.renderer(
                        &self.primary_render_node,
                        &device.render_node.unwrap_or(self.primary_render_node),
                        drm.format(),
                    )?;
                    set_frame_blend_tty(&mut renderer, None);
                    let scale = output.current_scale();
                    if m.sink.current_scale().fractional_scale() != scale.fractional_scale() {
                        m.sink.change_current_state(None, None, Some(scale), None);
                    }
                    let src = output
                        .current_transform()
                        .transform_size(output.current_mode().unwrap().size);
                    let (factor, offset) = fit(src, m.sink.current_mode().unwrap().size);
                    let ctx = RenderCtx {
                        renderer: &mut renderer,
                        target: RenderTarget::Output,
                        xray: None,
                    };
                    let elements: Vec<_> = niri
                        .render_to_vec(ctx, output, true)
                        .into_iter()
                        .filter_map(|elem| {
                            CropRenderElement::from_element(
                                elem,
                                scale.fractional_scale(),
                                Rectangle::from_size(src),
                            )
                        })
                        .map(|elem| RescaleRenderElement::from_element(elem, (0, 0).into(), factor))
                        .map(|elem| {
                            RelocateRenderElement::from_element(elem, offset, Relocate::Relative)
                        })
                        .collect();
                    let frame = drm.render_frame(
                        &mut renderer,
                        &elements,
                        [0., 0., 0., 1.],
                        FrameFlags::empty(),
                        PresentationMode::VSync,
                    )?;
                    if !frame.is_empty {
                        if let PrimaryPlaneElement::Swapchain(element) = &frame.primary_element {
                            if let Some(fd) = element.sync.export() {
                                niri.stamp_release_fences(output, fd.as_fd());
                            } else if frame.needs_sync() {
                                element.sync.wait()?;
                            }
                        }
                        drm.queue_frame((OutputPresentationFeedback::new(&m.sink), time))?;
                        m.pending = true;
                    }
                    Ok(())
                };
                if let Err(e) = draw() {
                    warn!("Mirror rendering failed, restoring extended desktop: {e:?}");
                    self.projection = None;
                    niri.event_loop.insert_idle(|state| {
                        state.backend.on_output_config_changed(&mut state.niri)
                    });
                }
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn fit_preserves_aspect_ratio() {
        let laptop = (3120, 2080).into();
        assert_eq!(fit(laptop, (1920, 1080).into()).1, (150, 0));
        assert_eq!(fit(laptop, (1024, 768).into()).1, (0, 42));
        assert_eq!(fit(laptop, laptop), (1., (0, 0)));
        assert_eq!(fit((1280, 720).into(), (1920, 1080).into()), (1.5, (0, 0)));
    }
    #[test]
    fn projection_is_scoped_to_a_pair() {
        for mode in [
            ProjectionMode::Internal,
            ProjectionMode::External,
            ProjectionMode::Mirror,
            ProjectionMode::Extend,
        ] {
            let p = Projection {
                source: "eDP-1".into(),
                target: "HDMI-A-1".into(),
                mode,
                first_frame: None,
            };
            assert_eq!(p.disabled("HDMI-A-1"), mode == ProjectionMode::Internal);
            assert_eq!(p.disabled("eDP-1"), mode == ProjectionMode::External);
            assert!(!p.disabled("DP-1") && !p.mirrors("DP-1"));
            assert_eq!(p.mirrors("HDMI-A-1"), mode == ProjectionMode::Mirror);
        }
    }
}

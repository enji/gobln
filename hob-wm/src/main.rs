mod config;
mod layout;
mod state;

use std::sync::Arc;
use std::time::Duration;

use calloop::generic::Generic;
use calloop::{EventLoop, Interest, Mode as CalloopMode, PostAction};
use smithay::backend::renderer::element::surface::{
    WaylandSurfaceRenderElement, render_elements_from_surface_tree,
};
use smithay::backend::renderer::glow::GlowRenderer;
use smithay::backend::renderer::utils::draw_render_elements;
use smithay::backend::renderer::{Color32F, Frame, Renderer};
use smithay::backend::winit::{self, WinitEvent};
use smithay::reexports::wayland_server::Display;
use smithay::utils::{Point, Rectangle, Transform};
use smithay::wayland::socket::ListeningSocketSource;
use tracing::{error, info};

use crate::state::{ClientState, HobWmState};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let mut event_loop: EventLoop<'static, HobWmState> = EventLoop::try_new()?;
    let display: Display<HobWmState> = Display::new()?;
    let dh = display.handle();

    let (mut backend, winit_evt) = winit::init::<GlowRenderer>()?;
    // Note: GPU/EGL Wayland clients (e.g. alacritty) need Smithay's `use_system_lib`
    // feature + `backend.renderer().bind_wl_display(&dh)` to import wl_egl_window buffers.
    // `wl_shm` clients (e.g. hob_wayland_smoke) work directly without it.

    let initial_phys = backend.window_size();
    let initial_logical = initial_phys.to_logical(1);
    let mut wm = HobWmState::new(dh.clone(), initial_logical);

    let socket = ListeningSocketSource::new_auto()?;
    let socket_name = socket.socket_name().to_string_lossy().into_owned();
    info!("hob-wm listening on WAYLAND_DISPLAY={socket_name}");
    println!("WAYLAND_DISPLAY={socket_name}");

    let handle = event_loop.handle();
    handle.insert_source(socket, move |client_stream, _, state| {
        if let Err(e) = state
            .display_handle
            .insert_client(client_stream, Arc::new(ClientState::default()))
        {
            error!("failed to insert Wayland client: {e}");
        }
    })?;

    handle.insert_source(
        Generic::new(display, Interest::READ, CalloopMode::Level),
        |_, display, state| {
            // Safety: `display` is owned exclusively by this event source.
            unsafe {
                if let Err(e) = display.get_mut().dispatch_clients(state) {
                    error!("dispatch_clients error: {e}");
                }
            }
            Ok(PostAction::Continue)
        },
    )?;

    handle.insert_source(winit_evt, move |event, _, state| match event {
        WinitEvent::Resized { size, .. } => {
            state.resize_output(size.to_logical(1));
        }
        WinitEvent::Input(input_ev) => {
            state.process_input_event(input_ev);
        }
        WinitEvent::CloseRequested => {
            state.running = false;
        }
        WinitEvent::Redraw | WinitEvent::Focus(_) => {}
    })?;

    let mut elements: Vec<WaylandSurfaceRenderElement<GlowRenderer>> = Vec::new();
    let mut last_render_counts: Option<(usize, usize)> = None;

    while wm.running {
        // Flush any pending outgoing events before waiting for input/client reads.
        let _ = wm.display_handle.flush_clients();
        event_loop.dispatch(Some(Duration::from_millis(16)), &mut wm)?;
        let phys_size = backend.window_size();
        let output_rect = Rectangle::new((0, 0).into(), phys_size);

        let layers_above = wm.layer_surfaces_above();
        let layers_below = wm.layer_surfaces_below();
        let order = wm.layout.compute_render_order(&wm.config.layout.z_order);

        {
            let (renderer, mut fb) = backend.bind()?;
            elements.clear();
            // `draw_render_elements` expects FRONT-TO-BACK order (it culls opaque regions
            // front-to-back and inserts surviving elements at index 0 to draw back-to-front).
            for (ls, loc) in &layers_above {
                let loc_phys = loc.to_physical(1);
                elements.extend(render_elements_from_surface_tree(
                    renderer,
                    ls.wl_surface(),
                    loc_phys,
                    1.0,
                    1.0,
                    smithay::backend::renderer::element::Kind::Unspecified,
                ));
            }
            for &id in order.iter().rev() {
                if let Some(entry) = wm.windows.get(&id)
                    && let Some(tl) = entry.window.toplevel()
                {
                    let loc_phys: Point<i32, smithay::utils::Physical> =
                        (entry.rect.x, entry.rect.y).into();
                    elements.extend(render_elements_from_surface_tree(
                        renderer,
                        tl.wl_surface(),
                        loc_phys,
                        1.0,
                        1.0,
                        smithay::backend::renderer::element::Kind::Unspecified,
                    ));
                }
            }
            for (ls, loc) in &layers_below {
                let loc_phys = loc.to_physical(1);
                elements.extend(render_elements_from_surface_tree(
                    renderer,
                    ls.wl_surface(),
                    loc_phys,
                    1.0,
                    1.0,
                    smithay::backend::renderer::element::Kind::Unspecified,
                ));
            }

            let counts = (order.len(), elements.len());
            if last_render_counts != Some(counts) {
                info!(
                    "render order_windows={} elements={} size={}x{}",
                    counts.0, counts.1, phys_size.w, phys_size.h
                );
                last_render_counts = Some(counts);
            }

            let mut frame = renderer.render(&mut fb, phys_size, Transform::Flipped180)?;
            frame.clear(Color32F::new(0.08, 0.09, 0.11, 1.0), &[output_rect])?;
            if let Err(e) = draw_render_elements(&mut frame, 1.0, &elements, &[output_rect]) {
                error!("draw_render_elements error: {e}");
            }
            if let Err(e) = frame.finish() {
                error!("frame.finish error: {e}");
            }
        }
        backend.submit(None)?;

        // Send frame callbacks so clients (e.g. alacritty) continue rendering.
        let elapsed = wm.start_time.elapsed();
        for &id in &order {
            if let Some(entry) = wm.windows.get(&id) {
                entry.window.send_frame(
                    &wm.output,
                    elapsed,
                    Some(Duration::ZERO),
                    |_, _| Some(wm.output.clone()),
                );
            }
        }
        for (ls, _) in layers_above.iter().chain(layers_below.iter()) {
            ls.send_frame(
                &wm.output,
                elapsed,
                Some(Duration::ZERO),
                |_, _| Some(wm.output.clone()),
            );
        }

        let _ = wm.display_handle.flush_clients();
    }

    Ok(())
}

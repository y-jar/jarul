//! Backdrop blur: asking the compositor for it.
//!
//! A Wayland client can only draw into its own surface; it can never read the
//! pixels of windows behind it. So a true blur of "what is behind the launcher"
//! can only be done by the compositor. jarul supports three routes to it:
//!
//! 1. **`ext-background-effect-v1`**, the standard staging protocol
//!    (Hyprland, KDE Plasma 6.x, others adopting it).
//! 2. **`org_kde_kwin_blur`**, KDE's older protocol (KWin and compositors that
//!    copied it).
//! 3. **Compositor rules**, no code needed here. The layer surface advertises
//!    the namespace `jarul`, so rules can match it. Examples are in the README
//!    (mango, Hyprland, SwayFX, niri).
//!
//! All blur routes need the panel to be translucent; see `opacity` in the
//! config and [`crate::ui::theme::Theme`].

use sctk::compositor::{CompositorState, Region};
use sctk::dispatch2::Dispatch2;
use sctk::reexports::client as wayland_client;
use wayland_client::globals::GlobalList;
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_client::{Connection, Proxy, QueueHandle};
use wayland_protocols::ext::background_effect::v1::client::{
    ext_background_effect_manager_v1::ExtBackgroundEffectManagerV1,
    ext_background_effect_surface_v1::ExtBackgroundEffectSurfaceV1,
};
use wayland_protocols_plasma::blur::client::{
    org_kde_kwin_blur::OrgKdeKwinBlur, org_kde_kwin_blur_manager::OrgKdeKwinBlurManager,
};

/// A region large enough to cover any launcher surface; the compositor clips
/// the blur region to the surface bounds.
const WHOLE_SURFACE: i32 = 16384;

/// User data attached to every blur protocol object (no state needed).
#[derive(Clone, Copy)]
pub struct BlurData;

/// Protocol objects kept alive for the lifetime of the surface.
///
/// Dropping the objects would remove the effect, so they are held (never read)
/// by [`CompositorBlur`].
#[allow(dead_code)]
enum Held {
    Ext(ExtBackgroundEffectManagerV1, ExtBackgroundEffectSurfaceV1),
    Kde(OrgKdeKwinBlurManager, OrgKdeKwinBlur),
}

/// A blur request registered with the compositor through a protocol.
pub struct CompositorBlur {
    _held: Held,
    _region: Region,
}

impl CompositorBlur {
    /// Tries the standard protocol first, then KDE's. Returns `None` when the
    /// compositor offers neither (compositor rules may still blur the surface).
    pub fn request<State>(
        globals: &GlobalList,
        qh: &QueueHandle<State>,
        compositor: &CompositorState,
        surface: &WlSurface,
    ) -> Option<CompositorBlur>
    where
        State: wayland_client::Dispatch<ExtBackgroundEffectManagerV1, BlurData>
            + wayland_client::Dispatch<ExtBackgroundEffectSurfaceV1, BlurData>
            + wayland_client::Dispatch<OrgKdeKwinBlurManager, BlurData>
            + wayland_client::Dispatch<OrgKdeKwinBlur, BlurData>
            + 'static,
    {
        let data = BlurData;
        let region = Region::new(compositor).ok()?;
        region.add(0, 0, WHOLE_SURFACE, WHOLE_SURFACE);

        if let Ok(manager) = globals.bind::<ExtBackgroundEffectManagerV1, State, _>(qh, 1..=1, data)
        {
            let effect = manager.get_background_effect(surface, qh, data);
            effect.set_blur_region(Some(region.wl_region()));
            return Some(CompositorBlur {
                _held: Held::Ext(manager, effect),
                _region: region,
            });
        }

        if let Ok(manager) = globals.bind::<OrgKdeKwinBlurManager, State, _>(qh, 1..=1, data) {
            let blur = manager.create(surface, qh, data);
            blur.set_region(Some(region.wl_region()));
            blur.commit();
            return Some(CompositorBlur {
                _held: Held::Kde(manager, blur),
                _region: region,
            });
        }

        None
    }
}

/// The blur protocol objects send nothing jarul needs to act on (the
/// `capabilities` event only says what the compositor could do).
macro_rules! silent_dispatch {
    ($($proxy:ty),+) => {$(
        impl<State> Dispatch2<$proxy, State> for BlurData {
            fn event(
                &self,
                _state: &mut State,
                _proxy: &$proxy,
                _event: <$proxy as Proxy>::Event,
                _conn: &Connection,
                _qh: &QueueHandle<State>,
            ) {
            }
        }
    )+};
}
silent_dispatch!(
    ExtBackgroundEffectManagerV1,
    ExtBackgroundEffectSurfaceV1,
    OrgKdeKwinBlurManager,
    OrgKdeKwinBlur
);

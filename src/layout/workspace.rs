use std::cmp::max;
use std::rc::Rc;
use std::time::Duration;

use niri_config::utils::MergeWith as _;
use niri_config::{
    CenterFocusedColumn, CornerRadius, OutputName, PresetSize, Workspace as WorkspaceConfig,
};
use niri_ipc::{ColumnDisplay, PositionChange, SizeChange, WindowLayout};
use smithay::backend::renderer::element::Kind;
use smithay::backend::renderer::gles::GlesRenderer;
use smithay::desktop::{layer_map_for_output, Window};
use smithay::output::Output;
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Logical, Point, Rectangle, Serial, Size, Transform};
use smithay::wayland::compositor::with_states;
use smithay::wayland::shell::xdg::SurfaceCachedState;

use super::floating::{FloatingSpace, FloatingSpaceRenderElement};
use super::scrolling::{
    Column, ColumnWidth, ScrollDirection, ScrollingSpace, ScrollingSpaceRenderElement,
};
use super::shadow::Shadow;
use super::tile::{Tile, TileRenderSnapshot};
use super::{
    ActivateWindow, HitType, InsertPosition, InteractiveResizeData, LayoutElement, Options,
    RemovedTile, SizeFrac,
};
use crate::animation::Clock;
use crate::layout::RenderLayer;
use crate::niri_render_elements;
use crate::render_helpers::renderer::NiriRenderer;
use crate::render_helpers::shadow::ShadowRenderElement;
use crate::render_helpers::solid_color::{SolidColorBuffer, SolidColorRenderElement};
use crate::render_helpers::xray::{Xray, XrayPos};
use crate::render_helpers::RenderCtx;
use crate::utils::id::IdCounter;
use crate::utils::transaction::{Transaction, TransactionBlocker};
use crate::utils::{
    ensure_min_max_size, ensure_min_max_size_maybe_zero, output_size, send_scale_transform,
    ResizeEdge,
};
use crate::window::ResolvedWindowRules;

#[derive(Debug)]
pub struct Workspace<W: LayoutElement> {
    /// The scrollable-tiling layout.
    pub(super) scrolling: ScrollingSpace<W>,

    /// The floating layout.
    pub(super) floating: FloatingSpace<W>,

    /// Whether the floating layout is active instead of the scrolling layout.
    floating_is_active: FloatingActive,

    /// Stage Manager state, present when `layout.stage-manager` is configured.
    stage_manager: Option<super::stage_manager::StageManagerState<W>>,

    /// Suppress auto-use-as-main while navigating with the mod key (e.g. Win+arrow).
    stage_manager_suppress_auto_use_as_main: bool,

    /// The original outputs of this workspace, in preference order.
    ///
    /// Most of the time this will be the workspace's current output, however, after an output
    /// disconnection, they may remain pointing to disconnected outputs.
    pub(super) original_outputs: Vec<OutputId>,

    /// Current output of this workspace.
    output: Option<Output>,

    /// Latest known output scale for this workspace.
    ///
    /// This should be set from the current workspace output, or, if all outputs have been
    /// disconnected, preserved until a new output is connected.
    scale: smithay::output::Scale,

    /// Latest known output transform for this workspace.
    ///
    /// This should be set from the current workspace output, or, if all outputs have been
    /// disconnected, preserved until a new output is connected.
    transform: Transform,

    /// Latest known view size for this workspace.
    ///
    /// This should be computed from the current workspace output size, or, if all outputs have
    /// been disconnected, preserved until a new output is connected.
    view_size: Size<f64, Logical>,

    /// Latest known working area for this workspace.
    ///
    /// Not rounded to physical pixels.
    ///
    /// This is similar to view size, but takes into account things like layer shell exclusive
    /// zones.
    working_area: Rectangle<f64, Logical>,

    /// This workspace's shadow in the overview.
    shadow: Shadow,

    /// This workspace's background.
    background_buffer: SolidColorBuffer,

    /// Clock for driving animations.
    pub(super) clock: Clock,

    /// Configurable properties of the layout as received from the parent monitor.
    pub(super) base_options: Rc<Options>,

    /// Configurable properties of the layout with logical sizes adjusted for the current `scale`.
    pub(super) options: Rc<Options>,

    /// Optional name of this workspace.
    pub(super) name: Option<String>,

    /// Layout config overrides for this workspace.
    layout_config: Option<niri_config::LayoutPart>,

    /// Unique ID of this workspace.
    id: WorkspaceId,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutputId(String);

impl OutputId {
    pub fn matches(&self, output: &Output) -> bool {
        let output_name = output.user_data().get::<OutputName>().unwrap();
        output_name.matches(&self.0)
    }
}

static WORKSPACE_ID_COUNTER: IdCounter = IdCounter::new();

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct WorkspaceId(u64);

impl WorkspaceId {
    fn next() -> WorkspaceId {
        WorkspaceId(WORKSPACE_ID_COUNTER.next())
    }

    pub fn get(self) -> u64 {
        self.0
    }

    pub fn specific(id: u64) -> Self {
        Self(id)
    }
}

niri_render_elements! {
    WorkspaceRenderElement<R> => {
        Scrolling = ScrollingSpaceRenderElement<R>,
        Floating = FloatingSpaceRenderElement<R>,
    }
}

#[derive(Debug)]
pub(super) struct InteractiveResize<W: LayoutElement> {
    pub window: W::Id,
    pub original_window_size: Size<f64, Logical>,
    pub data: InteractiveResizeData,
}

/// Resolved width or height in logical pixels.
#[derive(Debug, Clone, Copy)]
pub enum ResolvedSize {
    /// Size of the tile including borders.
    Tile(f64),
    /// Size of the window excluding borders.
    Window(f64),
}

/// Whether the floating space is active.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FloatingActive {
    /// The scrolling space is active.
    No,
    /// The scrolling space is active, but the floating space should render on top, even if the
    /// active scrolling window is fullscreen.
    ///
    /// This is necessary for focus-follows-mouse that activates but doesn't raise the window to
    /// avoid being annoying.
    NoButRaised,
    /// The floating space is active.
    Yes,
}

/// Where to put a newly added window.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum WorkspaceAddWindowTarget<'a, W: LayoutElement> {
    /// No particular preference.
    #[default]
    Auto,
    /// As a new column at this index.
    NewColumnAt(usize),
    /// Next to this existing window.
    NextTo(&'a W::Id),
}

impl OutputId {
    pub fn new(output: &Output) -> Self {
        let output_name = output.user_data().get::<OutputName>().unwrap();
        Self(output_name.format_make_model_serial_or_connector())
    }
}

impl FloatingActive {
    fn get(self) -> bool {
        self == Self::Yes
    }
}

impl<W: LayoutElement> Workspace<W> {
    pub fn new(output: Output, clock: Clock, options: Rc<Options>) -> Self {
        Self::new_with_config(output, None, clock, options)
    }

    pub fn new_with_config(
        output: Output,
        mut config: Option<WorkspaceConfig>,
        clock: Clock,
        base_options: Rc<Options>,
    ) -> Self {
        let mut original_outputs: Vec<OutputId> = config
            .as_ref()
            .map(|c| c.open_on_output.iter().cloned().map(OutputId).collect())
            .unwrap_or_default();
        if original_outputs.is_empty() {
            original_outputs.push(OutputId::new(&output));
        } else {
            Self::normalize_original_outputs(&mut original_outputs, &output);
        }

        let layout_config = config.as_mut().and_then(|c| c.layout.take().map(|x| x.0));

        let scale = output.current_scale();
        let options = Rc::new(
            Options::clone(&base_options)
                .with_merged_layout(layout_config.as_ref())
                .adjusted_for_scale(scale.fractional_scale()),
        );

        let view_size = output_size(&output);
        let working_area = compute_working_area(&output);

        let scrolling = ScrollingSpace::new(
            view_size,
            working_area,
            scale.fractional_scale(),
            clock.clone(),
            options.clone(),
        );

        let floating = FloatingSpace::new(
            view_size,
            working_area,
            scale.fractional_scale(),
            clock.clone(),
            options.clone(),
        );

        let shadow_config =
            compute_workspace_shadow_config(options.overview.workspace_shadow, view_size);

        let stage_manager = options
            .layout
            .stage_manager
            .as_ref()
            .map(|_| super::stage_manager::StageManagerState::new());

        Self {
            scrolling,
            floating,
            floating_is_active: FloatingActive::No,
            stage_manager,
            stage_manager_suppress_auto_use_as_main: false,
            original_outputs,
            scale,
            transform: output.current_transform(),
            view_size,
            working_area,
            shadow: Shadow::new(shadow_config),
            background_buffer: SolidColorBuffer::new(view_size, options.layout.background_color),
            output: Some(output),
            clock,
            base_options,
            options,
            name: config.map(|c| c.name.0),
            layout_config,
            id: WorkspaceId::next(),
        }
    }

    pub fn new_with_config_no_outputs(
        mut config: Option<WorkspaceConfig>,
        clock: Clock,
        base_options: Rc<Options>,
    ) -> Self {
        let original_outputs = config
            .as_ref()
            .map(|c| c.open_on_output.iter().cloned().map(OutputId).collect())
            .unwrap_or_default();

        let layout_config = config.as_mut().and_then(|c| c.layout.take().map(|x| x.0));

        let scale = smithay::output::Scale::Integer(1);
        let options = Rc::new(
            Options::clone(&base_options)
                .with_merged_layout(layout_config.as_ref())
                .adjusted_for_scale(scale.fractional_scale()),
        );

        let view_size = Size::from((1280., 720.));
        let working_area = Rectangle::from_size(Size::from((1280., 720.)));

        let scrolling = ScrollingSpace::new(
            view_size,
            working_area,
            scale.fractional_scale(),
            clock.clone(),
            options.clone(),
        );

        let floating = FloatingSpace::new(
            view_size,
            working_area,
            scale.fractional_scale(),
            clock.clone(),
            options.clone(),
        );

        let shadow_config =
            compute_workspace_shadow_config(options.overview.workspace_shadow, view_size);

        let stage_manager = options
            .layout
            .stage_manager
            .as_ref()
            .map(|_| super::stage_manager::StageManagerState::new());

        Self {
            scrolling,
            floating,
            floating_is_active: FloatingActive::No,
            stage_manager,
            stage_manager_suppress_auto_use_as_main: false,
            output: None,
            scale,
            transform: Transform::Normal,
            original_outputs,
            view_size,
            working_area,
            shadow: Shadow::new(shadow_config),
            background_buffer: SolidColorBuffer::new(view_size, options.layout.background_color),
            clock,
            base_options,
            options,
            name: config.map(|c| c.name.0),
            layout_config,
            id: WorkspaceId::next(),
        }
    }

    pub fn new_no_outputs(clock: Clock, options: Rc<Options>) -> Self {
        Self::new_with_config_no_outputs(None, clock, options)
    }

    pub fn id(&self) -> WorkspaceId {
        self.id
    }

    pub fn name(&self) -> Option<&String> {
        self.name.as_ref()
    }

    pub fn unname(&mut self) {
        self.name = None;
    }

    pub fn has_windows_or_name(&self) -> bool {
        self.has_windows() || self.name.is_some()
    }

    pub fn scale(&self) -> smithay::output::Scale {
        self.scale
    }

    pub fn advance_animations(&mut self) {
        self.scrolling.advance_animations();
        self.floating.advance_animations();
        self.stage_manager_tick();
    }

    pub fn are_animations_ongoing(&self) -> bool {
        self.scrolling.are_animations_ongoing()
            || self.floating.are_animations_ongoing()
            || self.stage_manager_timer_active()
    }

    fn stage_manager_tick(&mut self) {
        let Some(config) = self.options.layout.stage_manager.clone() else {
            return;
        };
        let Some(mut state) = self.stage_manager.take() else {
            return;
        };
        let mut changed = super::stage_manager::tick_auto_hide(self, &config, &mut state);
        changed |= super::stage_manager::tick_auto_use_as_main(
            self,
            &config,
            &mut state,
            self.stage_manager_suppress_auto_use_as_main,
        );
        self.stage_manager = Some(state);
        if changed {
            self.apply_stage_manager_layout();
        }
    }

    pub(super) fn set_stage_manager_suppress_auto_use_as_main(&mut self, suppress: bool) {
        if self.stage_manager_suppress_auto_use_as_main == suppress {
            return;
        }
        self.stage_manager_suppress_auto_use_as_main = suppress;
        if suppress {
            self.stage_manager_clear_interaction();
        }
    }

    pub(super) fn stage_manager_clear_interaction(&mut self) {
        if let Some(state) = &mut self.stage_manager {
            state.clear_pointer_hover();
            state.clear_auto_use_as_main_timer();
        }
    }

    fn stage_manager_timer_active(&self) -> bool {
        let Some(config) = self.options.layout.stage_manager.as_ref() else {
            return false;
        };
        self.stage_manager.as_ref().is_some_and(|state| {
            state.auto_hide_timer_active(config)
                || (!self.stage_manager_suppress_auto_use_as_main
                    && state.auto_use_as_main_timer_active(config))
        })
    }

    pub fn are_transitions_ongoing(&self) -> bool {
        self.scrolling.are_transitions_ongoing() || self.floating.are_transitions_ongoing()
    }

    pub fn update_render_elements(&mut self, is_active: bool, layer: RenderLayer) {
        self.scrolling
            .update_render_elements(is_active && !self.floating_is_active.get(), layer);

        let view_rect = Rectangle::from_size(self.view_size);
        self.floating.update_render_elements(
            is_active && self.floating_is_active.get(),
            view_rect,
            layer,
        );

        if layer.is_normal() {
            self.shadow.update_render_elements(
                self.view_size,
                true,
                CornerRadius::default(),
                self.scale.fractional_scale(),
                1.,
            );
        }
    }

    pub fn update_config(&mut self, base_options: Rc<Options>) {
        let scale = self.scale.fractional_scale();
        let options = Rc::new(
            Options::clone(&base_options)
                .with_merged_layout(self.layout_config.as_ref())
                .adjusted_for_scale(scale),
        );

        let had_stage_manager = self.options.layout.stage_manager.is_some();
        let has_stage_manager = options.layout.stage_manager.is_some();

        if has_stage_manager && !had_stage_manager {
            self.stage_manager = Some(super::stage_manager::StageManagerState::from_workspace(
                self,
            ));
        } else if !has_stage_manager && had_stage_manager {
            if self.stage_manager.is_some() {
                super::stage_manager::disable(self);
            }
            self.stage_manager = None;
        }

        self.scrolling.update_config(
            self.view_size,
            self.working_area,
            self.scale.fractional_scale(),
            options.clone(),
        );

        self.floating.update_config(
            self.view_size,
            self.working_area,
            self.scale.fractional_scale(),
            options.clone(),
        );

        let shadow_config =
            compute_workspace_shadow_config(options.overview.workspace_shadow, self.view_size);
        self.shadow.update_config(shadow_config);

        self.background_buffer
            .set_color(options.layout.background_color);

        self.base_options = base_options;
        self.options = options;

        self.apply_stage_manager_layout();
    }

    pub fn update_layout_config(&mut self, layout_config: Option<niri_config::LayoutPart>) {
        if self.layout_config == layout_config {
            return;
        }

        self.layout_config = layout_config;
        self.update_config(self.base_options.clone());
    }

    pub fn update_shaders(&mut self) {
        self.scrolling.update_shaders();
        self.floating.update_shaders();
        self.shadow.update_shaders();
    }

    pub fn windows(&self) -> impl Iterator<Item = &W> + '_ {
        self.tiles().map(Tile::window)
    }

    pub fn windows_mut(&mut self) -> impl Iterator<Item = &mut W> + '_ {
        self.tiles_mut().map(Tile::window_mut)
    }

    pub fn tiles(&self) -> impl Iterator<Item = &Tile<W>> + '_ {
        let scrolling = self.scrolling.tiles();
        let floating = self.floating.tiles();
        scrolling.chain(floating)
    }

    pub fn tiles_mut(&mut self) -> impl Iterator<Item = &mut Tile<W>> + '_ {
        let scrolling = self.scrolling.tiles_mut();
        let floating = self.floating.tiles_mut();
        scrolling.chain(floating)
    }

    pub fn is_floating(&self, id: &W::Id) -> bool {
        self.floating.has_window(id)
    }

    pub fn current_output(&self) -> Option<&Output> {
        self.output.as_ref()
    }

    pub(super) fn find_preferred_output<'a>(
        &self,
        outputs: impl Iterator<Item = &'a Output> + Clone,
    ) -> Option<usize> {
        self.original_outputs
            .iter()
            .find_map(|id| outputs.clone().position(|output| id.matches(output)))
    }

    pub fn active_window(&self) -> Option<&W> {
        if self.floating_is_active.get() {
            self.floating.active_window()
        } else {
            self.scrolling.active_window()
        }
    }

    /// Window to focus when the pointer enters this workspace's monitor without clicking.
    pub fn focus_follows_mouse_monitor_target(&self) -> Option<W::Id> {
        if let Some(state) = &self.stage_manager {
            if state.parallel_stage_active() {
                return self.active_window().map(|w| w.id().clone());
            }
            if let Some(active) = self.active_window() {
                let id = active.id().clone();
                if state.is_stage_window(&id) {
                    return Some(state.resolve_activation_target(self, &id));
                }
            }
            if let Some(main) = state
                .active_group
                .as_ref()
                .and_then(|group| group.windows.first())
            {
                return Some(state.resolve_activation_target(self, main));
            }
        }

        self.active_window().map(|w| w.id().clone())
    }

    pub fn stage_manager_parallel_active(&self) -> bool {
        self.stage_manager
            .as_ref()
            .is_some_and(|state| state.parallel_stage_active())
    }

    pub fn active_window_mut(&mut self) -> Option<&mut W> {
        if self.floating_is_active.get() {
            self.floating.active_window_mut()
        } else {
            self.scrolling.active_window_mut()
        }
    }

    pub fn is_active_pending_fullscreen(&self) -> bool {
        self.scrolling.is_active_pending_fullscreen()
    }

    pub fn set_output(&mut self, output: Option<Output>) {
        if self.output == output {
            return;
        }

        if let Some(output) = self.output.take() {
            for win in self.windows() {
                win.output_leave(&output);
            }
        }

        self.output = output;

        if let Some(output) = &self.output {
            if self.original_outputs.is_empty() {
                self.original_outputs.push(OutputId::new(output));
            } else {
                // Normalize original outputs: possibly replace connectors with make/model/serial.
                Self::normalize_original_outputs(&mut self.original_outputs, output);
            }

            self.update_output_size();

            for win in self.windows() {
                self.enter_output_for_window(win);
            }
        }
    }

    fn normalize_original_outputs(outputs: &mut Vec<OutputId>, output: &Output) {
        for id in &mut *outputs {
            if id.matches(output) {
                *id = OutputId::new(output);
            }
        }

        // Connector and make/model/serial candidates may resolve to the same output.
        for idx in (0..outputs.len()).rev() {
            if outputs[..idx].contains(&outputs[idx]) {
                outputs.remove(idx);
            }
        }
    }

    fn enter_output_for_window(&self, window: &W) {
        if let Some(output) = &self.output {
            window.set_preferred_scale_transform(self.scale, self.transform);
            window.output_enter(output);
        }
    }

    pub fn update_output_size(&mut self) {
        let output = self.output.as_ref().unwrap();
        let scale = output.current_scale();
        let transform = output.current_transform();
        let view_size = output_size(output);
        let working_area = compute_working_area(output);
        self.set_view_size(scale, transform, view_size, working_area);
    }

    fn set_view_size(
        &mut self,
        scale: smithay::output::Scale,
        transform: Transform,
        size: Size<f64, Logical>,
        working_area: Rectangle<f64, Logical>,
    ) {
        let scale_transform_changed = self.transform != transform
            || self.scale.integer_scale() != scale.integer_scale()
            || self.scale.fractional_scale() != scale.fractional_scale();
        if !scale_transform_changed && self.view_size == size && self.working_area == working_area {
            return;
        }

        let fractional_scale_changed = self.scale.fractional_scale() != scale.fractional_scale();

        self.scale = scale;
        self.transform = transform;
        self.view_size = size;
        self.working_area = working_area;

        if fractional_scale_changed {
            // Options need to be recomputed for the new scale.
            self.update_config(self.base_options.clone());
        } else {
            // Pass our existing options as is.
            self.scrolling.update_config(
                size,
                working_area,
                scale.fractional_scale(),
                self.options.clone(),
            );
            self.floating.update_config(
                size,
                working_area,
                scale.fractional_scale(),
                self.options.clone(),
            );

            let shadow_config =
                compute_workspace_shadow_config(self.options.overview.workspace_shadow, size);
            self.shadow.update_config(shadow_config);
        }

        self.background_buffer.resize(size);

        self.apply_stage_manager_layout();

        if scale_transform_changed {
            for window in self.windows() {
                window.set_preferred_scale_transform(self.scale, self.transform);
            }
        }
    }

    pub fn view_size(&self) -> Size<f64, Logical> {
        self.view_size
    }

    pub fn make_tile(&self, window: W) -> Tile<W> {
        Tile::new(
            window,
            self.view_size,
            self.scale.fractional_scale(),
            self.clock.clone(),
            self.options.clone(),
        )
    }

    pub fn add_tile(
        &mut self,
        mut tile: Tile<W>,
        target: WorkspaceAddWindowTarget<W>,
        activate: ActivateWindow,
        width: ColumnWidth,
        is_full_width: bool,
        is_floating: bool,
        anim: Option<niri_config::Animation>,
    ) {
        self.enter_output_for_window(tile.window());
        tile.restore_to_floating = is_floating;

        let window_id = tile.window().id().clone();
        let stage_manager_active = self.options.layout.stage_manager.is_some();

        let is_stage_dialog = stage_manager_active
            && self
                .stage_manager
                .as_ref()
                .is_some_and(|state| state.is_window_child_of_active(self, tile.window()));

        // A window that would normally be focused takes over the stage. Others go to the strip.
        let is_fullscreen = self.is_active_pending_fullscreen();
        let take_stage = match &target {
            WorkspaceAddWindowTarget::Auto => activate.map_smart(|| !is_fullscreen),
            WorkspaceAddWindowTarget::NewColumnAt(_) => activate.map_smart(|| false),
            WorkspaceAddWindowTarget::NextTo(next_to) => activate.map_smart(|| {
                !is_fullscreen && self.active_window().is_some_and(|win| win.id() == *next_to)
            }),
        };

        // The tile must not grab the focus before Stage Manager decides where it goes.
        let activate = if is_stage_dialog {
            ActivateWindow::Yes
        } else if stage_manager_active
            && self.stage_manager.as_ref().is_some_and(|state| {
                state.active_group.is_some()
                    || !state.cast_groups.is_empty()
                    || !state.hidden_groups.is_empty()
            })
        {
            ActivateWindow::No
        } else {
            activate
        };

        match target {
            WorkspaceAddWindowTarget::Auto => {
                // Don't steal focus from an active fullscreen window.
                let activate = activate.map_smart(|| !self.is_active_pending_fullscreen());

                // If the tile is pending maximized or fullscreen, open it in the scrolling layout
                // where it can do that.
                if is_floating && tile.window().pending_sizing_mode().is_normal() {
                    self.floating.add_tile(tile, activate);

                    if activate || self.scrolling.is_empty() {
                        self.floating_is_active = FloatingActive::Yes;
                    }
                } else {
                    self.scrolling
                        .add_tile(None, tile, activate, width, is_full_width, anim);

                    if activate {
                        self.floating_is_active = FloatingActive::No;
                    }
                }
            }
            WorkspaceAddWindowTarget::NewColumnAt(col_idx) => {
                let activate = activate.map_smart(|| false);
                self.scrolling
                    .add_tile(Some(col_idx), tile, activate, width, is_full_width, anim);

                if activate {
                    self.floating_is_active = FloatingActive::No;
                }
            }
            WorkspaceAddWindowTarget::NextTo(next_to) => {
                let activate = activate.map_smart(|| self.active_window().unwrap().id() == next_to);

                let floating_has_window = self.floating.has_window(next_to);

                if is_floating && tile.window().pending_sizing_mode().is_normal() {
                    if floating_has_window {
                        self.floating.add_tile_above(next_to, tile, activate);
                    } else {
                        // FIXME: use static pos
                        let (next_to_tile, render_pos, _visible) = self
                            .scrolling
                            .tiles_with_render_positions()
                            .find(|(tile, _, _)| tile.window().id() == next_to)
                            .unwrap();

                        // Position the new tile in the center above the next_to tile. Think a
                        // dialog opening on top of a window.
                        let tile_size = tile.tile_size();
                        let pos = render_pos
                            + (next_to_tile.tile_size().to_point() - tile_size.to_point())
                                .downscale(2.);
                        let pos = self.floating.clamp_within_working_area(pos, tile_size);
                        let pos = self.floating.logical_to_size_frac(pos);
                        tile.floating_pos = Some(pos);

                        self.floating.add_tile(tile, activate);
                    }

                    if activate || self.scrolling.is_empty() {
                        self.floating_is_active = FloatingActive::Yes;
                    }
                } else if floating_has_window {
                    self.scrolling
                        .add_tile(None, tile, activate, width, is_full_width, anim);

                    if activate {
                        self.floating_is_active = FloatingActive::No;
                    }
                } else {
                    self.scrolling.add_tile_right_of(
                        next_to,
                        tile,
                        activate,
                        width,
                        is_full_width,
                        anim,
                    );

                    if activate {
                        self.floating_is_active = FloatingActive::No;
                    }
                }
            }
        }

        if stage_manager_active {
            let max_cast = self
                .options
                .layout
                .stage_manager
                .as_ref()
                .map(|c| c.max_cast_groups)
                .unwrap_or(6);
            let on_stage = if self.stage_manager.is_some() {
                let mut state = self.stage_manager.take().unwrap();
                state.on_window_added(self, window_id.clone(), take_stage, max_cast);
                let on_stage = state.is_stage_window(&window_id);
                self.stage_manager = Some(state);
                on_stage
            } else {
                false
            };
            // This moves the tile to the floating layout, so it has to come before activation.
            self.apply_stage_manager_layout();
            if on_stage {
                self.activate_window(&window_id);
            }
        }
    }

    pub fn add_tile_to_column(
        &mut self,
        col_idx: usize,
        tile_idx: Option<usize>,
        tile: Tile<W>,
        activate: bool,
    ) {
        self.enter_output_for_window(tile.window());
        self.scrolling
            .add_tile_to_column(col_idx, tile_idx, tile, activate);

        if activate {
            self.floating_is_active = FloatingActive::No;
        }
    }

    pub fn add_column(
        &mut self,
        column: Column<W>,
        activate: bool,
        anim: Option<niri_config::Animation>,
    ) {
        for (tile, _) in column.tiles() {
            self.enter_output_for_window(tile.window());
        }

        self.scrolling.add_column(None, column, activate, anim);

        if activate {
            self.floating_is_active = FloatingActive::No;
        }
    }

    fn update_focus_floating_tiling_after_removing(&mut self, removed_from_floating: bool) {
        if removed_from_floating {
            if self.floating.is_empty() {
                self.floating_is_active = FloatingActive::No;
            }
        } else {
            // Scrolling should remain focused if both are empty.
            if self.scrolling.is_empty() && !self.floating.is_empty() {
                self.floating_is_active = FloatingActive::Yes;
            }
        }
    }

    pub fn remove_tile(&mut self, id: &W::Id, transaction: Transaction) -> RemovedTile<W> {
        self.remove_tile_inner(id, transaction, false)
    }

    pub fn remove_tile_for_interactive_move(
        &mut self,
        id: &W::Id,
        transaction: Transaction,
    ) -> RemovedTile<W> {
        if let Some(state) = &mut self.stage_manager {
            state.begin_interactive_move_stage(id.clone());
        }
        self.remove_tile_inner(id, transaction, true)
    }

    fn remove_tile_inner(
        &mut self,
        id: &W::Id,
        transaction: Transaction,
        for_interactive_move: bool,
    ) -> RemovedTile<W> {
        let was_active = self.active_window().is_some_and(|win| win.id() == id);
        let mut from_floating = false;
        let removed = if self.floating.has_window(id) {
            from_floating = true;
            if for_interactive_move {
                self.floating.remove_tile_for_interactive_move(id)
            } else {
                self.floating.remove_tile(id)
            }
        } else {
            self.scrolling.remove_tile(id, transaction)
        };

        if let Some(output) = &self.output {
            removed.tile.window().output_leave(output);
        }

        self.update_focus_floating_tiling_after_removing(from_floating);

        if self.options.layout.stage_manager.is_some() {
            let max_cast = self
                .options
                .layout
                .stage_manager
                .as_ref()
                .map(|c| c.max_cast_groups)
                .unwrap_or(6);
            if let Some(mut state) = self.stage_manager.take() {
                state.on_window_removed(self, id, max_cast);
                self.stage_manager = Some(state);
            }
            let skip_layout = self
                .stage_manager
                .as_ref()
                .is_some_and(|state| state.is_interactive_move_of(id));
            if !skip_layout {
                self.apply_stage_manager_layout();
                // Otherwise the focus lands on whichever window happens to be topmost.
                if was_active {
                    self.stage_manager_focus_main();
                }
            }
        }

        removed
    }

    pub(super) fn stage_manager_end_interactive_move(&mut self) {
        if let Some(state) = &mut self.stage_manager {
            state.end_interactive_move_stage();
        }
    }

    pub fn remove_active_column(&mut self) -> Option<Column<W>> {
        let from_floating = self.floating_is_active.get();
        if from_floating {
            return None;
        }

        let column = self.scrolling.remove_active_column()?;

        if let Some(output) = &self.output {
            for (tile, _) in column.tiles() {
                tile.window().output_leave(output);
            }
        }

        self.update_focus_floating_tiling_after_removing(from_floating);

        Some(column)
    }

    pub fn resolve_default_width(
        &self,
        default_width: Option<Option<PresetSize>>,
        is_floating: bool,
    ) -> Option<PresetSize> {
        match default_width {
            Some(Some(width)) => Some(width),
            Some(None) => None,
            None if is_floating => None,
            None => self.options.layout.default_column_width,
        }
    }

    pub fn resolve_default_height(
        &self,
        default_height: Option<Option<PresetSize>>,
        is_floating: bool,
    ) -> Option<PresetSize> {
        match default_height {
            Some(Some(height)) => Some(height),
            Some(None) => None,
            None if is_floating => None,
            // We don't have a global default at the moment.
            None => None,
        }
    }

    pub fn new_window_size(
        &self,
        width: Option<PresetSize>,
        height: Option<PresetSize>,
        is_floating: bool,
        rules: &ResolvedWindowRules,
        (min_size, max_size): (Size<i32, Logical>, Size<i32, Logical>),
    ) -> Size<i32, Logical> {
        let mut size = if is_floating {
            self.floating.new_window_size(width, height, rules)
        } else {
            self.scrolling.new_window_size(width, height, rules)
        };

        // If the window has a fixed size, or we're picking some fixed size, apply min and max
        // size. This is to ensure that a fixed-size window rule works on open, while still
        // allowing the window freedom to pick its default size otherwise.
        let (min_size, max_size) = rules.apply_min_max_size(min_size, max_size);
        size.w = ensure_min_max_size_maybe_zero(size.w, min_size.w, max_size.w);
        // For scrolling (where height is > 0) only ensure fixed height, since at runtime scrolling
        // will only honor fixed height currently.
        if min_size.h == max_size.h {
            size.h = ensure_min_max_size(size.h, min_size.h, max_size.h);
        } else if size.h > 0 {
            // Also always honor min height, scrolling always does.
            size.h = max(size.h, min_size.h);
        }

        size
    }

    pub fn configure_new_window(
        &self,
        window: &Window,
        width: Option<PresetSize>,
        height: Option<PresetSize>,
        is_floating: bool,
        rules: &ResolvedWindowRules,
    ) {
        window.with_surfaces(|surface, data| {
            send_scale_transform(surface, data, self.scale, self.transform);
        });

        let toplevel = window.toplevel().expect("no x11 support");
        let (min_size, max_size) = with_states(toplevel.wl_surface(), |state| {
            let mut guard = state.cached_state.get::<SurfaceCachedState>();
            let current = guard.current();
            (current.min_size, current.max_size)
        });
        toplevel.with_pending_state(|state| {
            if state.states.contains(xdg_toplevel::State::Fullscreen) {
                let size = self.view_size.to_i32_round();

                // We ignore the window's requested min/max here, but still apply our own.
                let size = rules.apply_max_size(size);
                let size = rules.apply_min_size(size);
                state.size = Some(size);
            } else if state.states.contains(xdg_toplevel::State::Maximized) {
                let size = self.working_area.size.to_i32_round();

                // We ignore the window's requested min/max here, but still apply our own.
                let size = rules.apply_max_size(size);
                let size = rules.apply_min_size(size);
                state.size = Some(size);
            } else {
                let size =
                    self.new_window_size(width, height, is_floating, rules, (min_size, max_size));
                state.size = Some(size);
            }

            if is_floating {
                state.bounds = Some(self.floating.new_window_toplevel_bounds(rules));
            } else {
                state.bounds = Some(self.scrolling.new_window_toplevel_bounds(rules));
            }
        });
    }

    pub(super) fn resolve_scrolling_width(
        &self,
        window: &W,
        width: Option<PresetSize>,
    ) -> ColumnWidth {
        let width = width.unwrap_or_else(|| PresetSize::Fixed(window.size().w));
        match width {
            PresetSize::Fixed(fixed) => {
                let mut fixed = f64::from(fixed);

                // Add border width since ColumnWidth includes borders.
                let rules = window.rules();
                let border = self.options.layout.border.merged_with(&rules.border);
                if !border.off {
                    fixed += border.width * 2.;
                }

                ColumnWidth::Fixed(fixed)
            }
            PresetSize::Proportion(prop) => ColumnWidth::Proportion(prop),
        }
    }

    pub fn focus_left(&mut self) -> bool {
        if self.stage_manager_try_focus_neighbor(super::stage_manager::FocusDirection::Left) {
            return true;
        }
        let changed = if self.floating_is_active.get() {
            self.floating.focus_left()
        } else {
            self.scrolling.focus_left()
        };
        if changed {
            self.stage_manager_follow_focus();
        }
        changed
    }

    pub fn focus_right(&mut self) -> bool {
        if self.stage_manager_try_focus_neighbor(super::stage_manager::FocusDirection::Right) {
            return true;
        }
        let changed = if self.floating_is_active.get() {
            self.floating.focus_right()
        } else {
            self.scrolling.focus_right()
        };
        if changed {
            self.stage_manager_follow_focus();
        }
        changed
    }

    pub fn focus_column_first(&mut self) {
        if self.floating_is_active.get() {
            self.floating.focus_leftmost();
            self.stage_manager_follow_focus();
        } else {
            self.scrolling.focus_column_first();
        }
    }

    pub fn focus_column_last(&mut self) {
        if self.floating_is_active.get() {
            self.floating.focus_rightmost();
            self.stage_manager_follow_focus();
        } else {
            self.scrolling.focus_column_last();
        }
    }

    pub fn focus_column_right_or_first(&mut self) {
        if !self.focus_right() {
            self.focus_column_first();
        }
    }

    pub fn focus_column_left_or_last(&mut self) {
        if !self.focus_left() {
            self.focus_column_last();
        }
    }

    pub fn focus_column(&mut self, index: usize) {
        if self.floating_is_active.get() {
            self.focus_tiling();
        }
        self.scrolling.focus_column(index);
    }

    pub fn focus_window_in_column(&mut self, index: u8) {
        if self.floating_is_active.get() {
            return;
        }
        self.scrolling.focus_window_in_column(index);
    }

    pub fn focus_down(&mut self) -> bool {
        if self.stage_manager_try_focus_neighbor(super::stage_manager::FocusDirection::Down) {
            return true;
        }
        let changed = if self.floating_is_active.get() {
            self.floating.focus_down()
        } else {
            self.scrolling.focus_down()
        };
        if changed {
            self.stage_manager_follow_focus();
        }
        changed
    }

    pub fn focus_up(&mut self) -> bool {
        if self.stage_manager_try_focus_neighbor(super::stage_manager::FocusDirection::Up) {
            return true;
        }
        let changed = if self.floating_is_active.get() {
            self.floating.focus_up()
        } else {
            self.scrolling.focus_up()
        };
        if changed {
            self.stage_manager_follow_focus();
        }
        changed
    }

    pub fn focus_down_or_left(&mut self) {
        if self.floating_is_active.get() {
            self.floating.focus_down();
        } else {
            self.scrolling.focus_down_or_left();
        }
    }

    pub fn focus_down_or_right(&mut self) {
        if self.floating_is_active.get() {
            self.floating.focus_down();
        } else {
            self.scrolling.focus_down_or_right();
        }
    }

    pub fn focus_up_or_left(&mut self) {
        if self.floating_is_active.get() {
            self.floating.focus_up();
        } else {
            self.scrolling.focus_up_or_left();
        }
    }

    pub fn focus_up_or_right(&mut self) {
        if self.floating_is_active.get() {
            self.floating.focus_up();
        } else {
            self.scrolling.focus_up_or_right();
        }
    }

    pub fn focus_window_top(&mut self) {
        if self.floating_is_active.get() {
            self.floating.focus_topmost();
            self.stage_manager_follow_focus();
        } else {
            self.scrolling.focus_top();
        }
    }

    pub fn focus_window_bottom(&mut self) {
        if self.floating_is_active.get() {
            self.floating.focus_bottommost();
            self.stage_manager_follow_focus();
        } else {
            self.scrolling.focus_bottom();
        }
    }

    pub fn focus_window_down_or_top(&mut self) {
        if !self.focus_down() {
            self.focus_window_top();
        }
    }

    pub fn focus_window_up_or_bottom(&mut self) {
        if !self.focus_up() {
            self.focus_window_bottom();
        }
    }

    pub fn move_left(&mut self, focus: bool) -> bool {
        if self.floating_is_active.get() {
            self.floating.move_left();
            true
        } else {
            self.scrolling.move_left(focus)
        }
    }

    pub fn move_right(&mut self, focus: bool) -> bool {
        if self.floating_is_active.get() {
            self.floating.move_right();
            true
        } else {
            self.scrolling.move_right(focus)
        }
    }

    pub fn move_column_to_first(&mut self, focus: bool) {
        if self.floating_is_active.get() {
            return;
        }
        self.scrolling.move_column_to_first(focus);
    }

    pub fn move_column_to_last(&mut self, focus: bool) {
        if self.floating_is_active.get() {
            return;
        }
        self.scrolling.move_column_to_last(focus);
    }

    pub fn move_column_to_index(&mut self, index: usize, focus: bool) {
        if self.floating_is_active.get() {
            return;
        }
        self.scrolling.move_column_to_index(index, focus);
    }

    pub fn move_down(&mut self, focus: bool) -> bool {
        if self.floating_is_active.get() {
            self.floating.move_down();
            true
        } else {
            self.scrolling.move_down(focus)
        }
    }

    pub fn move_up(&mut self, focus: bool) -> bool {
        if self.floating_is_active.get() {
            self.floating.move_up();
            true
        } else {
            self.scrolling.move_up(focus)
        }
    }

    pub fn consume_or_expel_window_left(&mut self, window: Option<&W::Id>) {
        if window.map_or(self.floating_is_active.get(), |id| {
            self.floating.has_window(id)
        }) {
            return;
        }
        self.scrolling.consume_or_expel_window_left(window);
    }

    pub fn consume_or_expel_window_right(&mut self, window: Option<&W::Id>) {
        if window.map_or(self.floating_is_active.get(), |id| {
            self.floating.has_window(id)
        }) {
            return;
        }
        self.scrolling.consume_or_expel_window_right(window);
    }

    pub fn consume_into_column(&mut self) {
        if self.floating_is_active.get() {
            return;
        }
        self.scrolling.consume_into_column();
    }

    pub fn expel_from_column(&mut self) {
        if self.floating_is_active.get() {
            return;
        }
        self.scrolling.expel_from_column();
    }

    pub fn swap_window_in_direction(&mut self, direction: ScrollDirection, focus: bool) {
        if self.floating_is_active.get() {
            return;
        }
        self.scrolling.swap_window_in_direction(direction, focus);
    }

    pub fn toggle_column_tabbed_display(&mut self) {
        if self.floating_is_active.get() {
            return;
        }
        self.scrolling.toggle_column_tabbed_display();
    }

    pub fn set_column_display(&mut self, display: ColumnDisplay) {
        if self.floating_is_active.get() {
            return;
        }
        self.scrolling.set_column_display(display);
    }

    pub fn center_column(&mut self) {
        if self.floating_is_active.get() {
            self.floating.center_window(None);
        } else {
            self.scrolling.center_column();
        }
    }

    pub fn center_window(&mut self, id: Option<&W::Id>) {
        if id.map_or(self.floating_is_active.get(), |id| {
            self.floating.has_window(id)
        }) {
            self.floating.center_window(id);
        } else {
            self.scrolling.center_window(id);
        }
    }

    pub fn center_visible_columns(&mut self) {
        if self.floating_is_active.get() {
            return;
        }
        self.scrolling.center_visible_columns();
    }

    pub fn toggle_width(&mut self, forwards: bool) {
        if self.floating_is_active.get() {
            self.floating.toggle_window_width(None, forwards);
            self.stage_manager_after_resize(None);
        } else {
            self.scrolling.toggle_width(forwards);
        }
    }

    pub fn toggle_full_width(&mut self) {
        if self.floating_is_active.get() {
            // Leave this unimplemented for now. For good UX, this probably needs moving the tile
            // to be against the left edge of the working area while it is full-width.
            return;
        }
        self.scrolling.toggle_full_width();
    }

    pub fn set_column_width(&mut self, change: SizeChange) {
        if self.floating_is_active.get() {
            self.floating.set_window_width(None, change, true);
            self.stage_manager_after_resize(None);
        } else {
            self.scrolling.set_window_width(None, change);
        }
    }

    pub fn set_window_width(&mut self, window: Option<&W::Id>, change: SizeChange) {
        if window.map_or(self.floating_is_active.get(), |id| {
            self.floating.has_window(id)
        }) {
            self.floating.set_window_width(window, change, true);
            self.stage_manager_after_resize(window);
        } else {
            self.scrolling.set_window_width(window, change);
        }
    }

    pub fn set_window_height(&mut self, window: Option<&W::Id>, change: SizeChange) {
        if window.map_or(self.floating_is_active.get(), |id| {
            self.floating.has_window(id)
        }) {
            self.floating.set_window_height(window, change, true);
            self.stage_manager_after_resize(window);
        } else {
            self.scrolling.set_window_height(window, change);
        }
    }

    pub fn reset_window_height(&mut self, window: Option<&W::Id>) {
        if window.map_or(self.floating_is_active.get(), |id| {
            self.floating.has_window(id)
        }) {
            return;
        }
        self.scrolling.reset_window_height(window);
    }

    pub fn toggle_window_width(&mut self, window: Option<&W::Id>, forwards: bool) {
        if window.map_or(self.floating_is_active.get(), |id| {
            self.floating.has_window(id)
        }) {
            self.floating.toggle_window_width(window, forwards);
            self.stage_manager_after_resize(window);
        } else {
            self.scrolling.toggle_window_width(window, forwards);
        }
    }

    pub fn toggle_window_height(&mut self, window: Option<&W::Id>, forwards: bool) {
        if window.map_or(self.floating_is_active.get(), |id| {
            self.floating.has_window(id)
        }) {
            self.floating.toggle_window_height(window, forwards);
            self.stage_manager_after_resize(window);
        } else {
            self.scrolling.toggle_window_height(window, forwards);
        }
    }

    pub fn expand_column_to_available_width(&mut self) {
        if self.floating_is_active.get() {
            return;
        }
        self.scrolling.expand_column_to_available_width();
    }

    pub fn set_fullscreen(&mut self, window: &W::Id, is_fullscreen: bool) {
        let mut restore_to_floating = false;
        if self.floating.has_window(window) {
            if is_fullscreen {
                restore_to_floating = true;
                self.toggle_window_floating(Some(window));
            } else {
                // Floating windows are never fullscreen, so this is an unfullscreen request for an
                // already unfullscreen window.
                return;
            }
        } else if !is_fullscreen {
            // The window is in the scrolling layout and we're requesting an unfullscreen. If it is
            // indeed fullscreen (i.e. this isn't a duplicate unfullscreen request), then we may
            // need to unfullscreen into floating.
            let col = self
                .scrolling
                .columns()
                .find(|col| col.contains(window))
                .unwrap();

            // When going from fullscreen to maximized, don't consider restore_to_floating yet.
            if col.is_pending_fullscreen() && !col.is_pending_maximized() {
                let (tile, _) = col
                    .tiles()
                    .find(|(tile, _)| tile.window().id() == window)
                    .unwrap();
                if tile.restore_to_floating {
                    // Unfullscreen and float in one call so it has a chance to notice and request a
                    // (0, 0) size, rather than the scrolling column size.
                    self.toggle_window_floating(Some(window));
                    return;
                }
            }
        }

        let tile = self
            .scrolling
            .tiles()
            .find(|tile| tile.window().id() == window)
            .unwrap();
        let was_normal = tile.window().pending_sizing_mode().is_normal();

        self.scrolling.set_fullscreen(window, is_fullscreen);

        // When going from normal to fullscreen, remember if we should unfullscreen to floating.
        let tile = self
            .scrolling
            .tiles_mut()
            .find(|tile| tile.window().id() == window)
            .unwrap();
        if was_normal && !tile.window().pending_sizing_mode().is_normal() {
            tile.restore_to_floating = restore_to_floating;
        }
    }

    pub fn toggle_fullscreen(&mut self, window: &W::Id) {
        let tile = self
            .tiles()
            .find(|tile| tile.window().id() == window)
            .unwrap();
        let current = tile.window().pending_sizing_mode().is_fullscreen();
        self.set_fullscreen(window, !current);
    }

    pub fn set_maximized(&mut self, window: &W::Id, maximize: bool) {
        let mut restore_to_floating = false;
        if self.floating.has_window(window) {
            if maximize {
                restore_to_floating = true;
                self.toggle_window_floating(Some(window));
            } else {
                // Floating windows are never maximized, so this is an unmaximize request for an
                // already unmaximized window.
                return;
            }
        } else if !maximize {
            // The window is in the scrolling layout and we're requesting to unmaximize. If it is
            // indeed maximized (i.e. this isn't a duplicate unmaximize request), then we may
            // need to unmaximize into floating.
            let tile = self
                .scrolling
                .tiles()
                .find(|tile| tile.window().id() == window)
                .unwrap();
            // The tile cannot unmaximize into fullscreen (pending_sizing_mode() will be fullscreen
            // in that case and not maximized), so this check works.
            if tile.window().pending_sizing_mode().is_maximized() && tile.restore_to_floating {
                // Unmaximize and float in one call so it has a chance to notice and request a
                // (0, 0) size, rather than the scrolling column size.
                self.toggle_window_floating(Some(window));
                return;
            }
        }

        let tile = self
            .scrolling
            .tiles()
            .find(|tile| tile.window().id() == window)
            .unwrap();
        let was_normal = tile.window().pending_sizing_mode().is_normal();

        self.scrolling.set_maximized(window, maximize);

        // When going from normal to maximized, remember if we should unmaximize to floating.
        let tile = self
            .scrolling
            .tiles_mut()
            .find(|tile| tile.window().id() == window)
            .unwrap();
        if was_normal && !tile.window().pending_sizing_mode().is_normal() {
            tile.restore_to_floating = restore_to_floating;
        }
    }

    pub fn toggle_maximized(&mut self, window: &W::Id) {
        let mut current = false;

        // We have to check the column property in case the window is in the scrolling layout and
        // both maximized and fullscreen. In this case, only the column knows whether it's
        // maximized.
        //
        // In the floating layout, windows cannot be maximized.
        if let Some(col) = self.scrolling.columns().find(|col| col.contains(window)) {
            current = col.is_pending_maximized();
        }

        self.set_maximized(window, !current);
    }

    pub fn toggle_window_floating(&mut self, id: Option<&W::Id>) {
        let active_id = self.active_window().map(|win| win.id().clone());
        let target_is_active = id.is_none_or(|id| Some(id) == active_id.as_ref());
        let Some(id) = id.cloned().or(active_id) else {
            return;
        };

        let (_, render_pos, _) = self
            .tiles_with_render_positions()
            .find(|(tile, _, _)| *tile.window().id() == id)
            .unwrap();

        if self.floating.has_window(&id) {
            let removed = self.floating.remove_tile(&id);
            // FIXME: compute closest pos?
            self.scrolling.add_tile(
                None,
                removed.tile,
                target_is_active,
                removed.width,
                removed.is_full_width,
                None,
            );
            if target_is_active {
                self.floating_is_active = FloatingActive::No;
            }
        } else {
            let mut removed = self.scrolling.remove_tile(&id, Transaction::new());
            removed.tile.stop_move_animations();

            // Come up with a default floating position close to the tile position.
            let stored_or_default = self.floating.stored_or_default_tile_pos(&removed.tile);
            if stored_or_default.is_none() {
                let offset =
                    if self.options.layout.center_focused_column == CenterFocusedColumn::Always {
                        Point::from((0., 0.))
                    } else {
                        Point::from((50., 50.))
                    };
                let pos = render_pos + offset;
                let size = removed.tile.tile_size();
                let pos = self.floating.clamp_within_working_area(pos, size);
                let pos = self.floating.logical_to_size_frac(pos);
                removed.tile.floating_pos = Some(pos);
            }

            self.floating.add_tile(removed.tile, target_is_active);
            if target_is_active {
                self.floating_is_active = FloatingActive::Yes;
            }
        }

        let (tile, new_render_pos) = self
            .tiles_with_render_positions_mut(false)
            .find(|(tile, _)| *tile.window().id() == id)
            .unwrap();

        tile.animate_move_from(render_pos - new_render_pos);
    }

    pub fn set_window_floating(&mut self, id: Option<&W::Id>, floating: bool) {
        if id.map_or(self.floating_is_active.get(), |id| {
            self.floating.has_window(id)
        }) == floating
        {
            return;
        }

        self.toggle_window_floating(id);
    }

    pub fn focus_floating(&mut self) {
        if !self.floating_is_active.get() {
            self.switch_focus_floating_tiling();
        }
    }

    pub fn focus_tiling(&mut self) {
        if self.floating_is_active.get() {
            self.switch_focus_floating_tiling();
        }
    }

    pub fn switch_focus_floating_tiling(&mut self) {
        if self.floating.is_empty() {
            // If floating is empty, keep focus on scrolling.
            return;
        } else if self.scrolling.is_empty() {
            // If floating isn't empty but scrolling is, keep focus on floating.
            return;
        }

        self.floating_is_active = if self.floating_is_active.get() {
            FloatingActive::No
        } else {
            FloatingActive::Yes
        };
    }

    pub fn move_floating_window(
        &mut self,
        id: Option<&W::Id>,
        x: PositionChange,
        y: PositionChange,
        animate: bool,
    ) {
        if id.map_or(self.floating_is_active.get(), |id| {
            self.floating.has_window(id)
        }) {
            self.floating.move_window(id, x, y, animate);
        } else {
            // If the target tile isn't floating, set its stored floating position.
            let tile = if let Some(id) = id {
                self.scrolling
                    .tiles_mut()
                    .find(|tile| tile.window().id() == id)
                    .unwrap()
            } else if let Some(tile) = self.scrolling.active_tile_mut() {
                tile
            } else {
                return;
            };

            let pos = self.floating.stored_or_default_tile_pos(tile);

            // If there's no stored floating position, we can only set both components at once, not
            // adjust.
            let pos = pos.or_else(|| {
                (matches!(
                    x,
                    PositionChange::SetFixed(_) | PositionChange::SetProportion(_)
                ) && matches!(
                    y,
                    PositionChange::SetFixed(_) | PositionChange::SetProportion(_)
                ))
                .then_some(Point::default())
            });

            let Some(mut pos) = pos else {
                return;
            };

            let working_area = self.floating.working_area();
            let available_width = working_area.size.w;
            let available_height = working_area.size.h;
            let working_area_loc = working_area.loc;

            const MAX_F: f64 = 10000.;

            match x {
                PositionChange::SetFixed(x) => pos.x = x + working_area_loc.x,
                PositionChange::SetProportion(prop) => {
                    let prop = (prop / 100.).clamp(0., MAX_F);
                    pos.x = available_width * prop + working_area_loc.x;
                }
                PositionChange::AdjustFixed(x) => pos.x += x,
                PositionChange::AdjustProportion(prop) => {
                    let current_prop = (pos.x - working_area_loc.x) / available_width.max(1.);
                    let prop = (current_prop + prop / 100.).clamp(0., MAX_F);
                    pos.x = available_width * prop + working_area_loc.x;
                }
            }
            match y {
                PositionChange::SetFixed(y) => pos.y = y + working_area_loc.y,
                PositionChange::SetProportion(prop) => {
                    let prop = (prop / 100.).clamp(0., MAX_F);
                    pos.y = available_height * prop + working_area_loc.y;
                }
                PositionChange::AdjustFixed(y) => pos.y += y,
                PositionChange::AdjustProportion(prop) => {
                    let current_prop = (pos.y - working_area_loc.y) / available_height.max(1.);
                    let prop = (current_prop + prop / 100.).clamp(0., MAX_F);
                    pos.y = available_height * prop + working_area_loc.y;
                }
            }

            let pos = self.floating.logical_to_size_frac(pos);
            tile.floating_pos = Some(pos);
        }
    }

    pub fn has_windows(&self) -> bool {
        self.windows().next().is_some()
    }

    pub fn has_window(&self, window: &W::Id) -> bool {
        self.windows().any(|win| win.id() == window)
    }

    pub fn find_wl_surface(&self, wl_surface: &WlSurface) -> Option<&W> {
        self.windows().find(|win| win.is_wl_surface(wl_surface))
    }

    pub fn find_wl_surface_mut(&mut self, wl_surface: &WlSurface) -> Option<&mut W> {
        self.windows_mut().find(|win| win.is_wl_surface(wl_surface))
    }

    pub fn tiles_with_render_positions(
        &self,
    ) -> impl Iterator<Item = (&Tile<W>, Point<f64, Logical>, bool)> {
        let scrolling = self.scrolling.tiles_with_render_positions();

        let floating = self.floating.tiles_with_render_positions();
        let visible = self.is_floating_visible();
        let floating = floating.map(move |(tile, pos)| (tile, pos, visible));

        floating.chain(scrolling)
    }

    pub fn tiles_with_render_positions_mut(
        &mut self,
        round: bool,
    ) -> impl Iterator<Item = (&mut Tile<W>, Point<f64, Logical>)> {
        let scrolling = self.scrolling.tiles_with_render_positions_mut(round);
        let floating = self.floating.tiles_with_render_positions_mut(round);
        floating.chain(scrolling)
    }

    pub fn tiles_with_ipc_layouts(&self) -> impl Iterator<Item = (&Tile<W>, WindowLayout)> {
        let scrolling = self.scrolling.tiles_with_ipc_layouts();
        let floating = self.floating.tiles_with_ipc_layouts();
        floating.chain(scrolling)
    }

    pub fn active_window_visual_rectangle(&self) -> Option<Rectangle<f64, Logical>> {
        if self.floating_is_active.get() {
            self.floating.active_window_visual_rectangle()
        } else {
            self.scrolling.active_window_visual_rectangle()
        }
    }

    pub fn popup_target_rect(
        &self,
        window: &W::Id,
        overflow: bool,
    ) -> Option<Rectangle<f64, Logical>> {
        if self.floating.has_window(window) {
            self.floating.popup_target_rect(window)
        } else {
            self.scrolling.popup_target_rect(window, overflow)
        }
    }

    pub fn render_scrolling<R: NiriRenderer>(
        &self,
        ctx: RenderCtx<R>,
        xray_pos: XrayPos,
        focus_ring: bool,
        layer: RenderLayer,
        push: &mut dyn FnMut(WorkspaceRenderElement<R>),
    ) {
        let scrolling_focus_ring = focus_ring && !self.floating_is_active();
        self.scrolling
            .render(ctx, xray_pos, scrolling_focus_ring, layer, &mut |elem| {
                push(elem.into())
            });
    }

    pub fn render_floating<R: NiriRenderer>(
        &self,
        ctx: RenderCtx<R>,
        xray_pos: XrayPos,
        focus_ring: bool,
        layer: RenderLayer,
        push: &mut dyn FnMut(WorkspaceRenderElement<R>),
    ) {
        if !self.is_floating_visible() && layer.is_normal() {
            return;
        }

        let view_rect = Rectangle::from_size(self.view_size);
        let floating_focus_ring = focus_ring && self.floating_is_active();
        self.floating.render(
            ctx,
            xray_pos,
            view_rect,
            floating_focus_ring,
            layer,
            &mut |elem| push(elem.into()),
        );
    }

    pub fn render_shadow<R: NiriRenderer>(
        &self,
        renderer: &mut R,
        push: &mut dyn FnMut(ShadowRenderElement),
    ) {
        self.shadow.render(renderer, Point::from((0., 0.)), push);
    }

    pub fn render_background(&self) -> SolidColorRenderElement {
        SolidColorRenderElement::from_buffer(
            &self.background_buffer,
            Point::new(0., 0.),
            1.,
            Kind::Unspecified,
        )
    }

    pub fn fullscreen_window_above_top_layer(&self) -> Option<&W> {
        self.scrolling.fullscreen_window_above_top_layer()
    }

    pub fn is_floating_visible(&self) -> bool {
        // If the focus is on a fullscreen scrolling window, hide the floating windows.
        matches!(
            self.floating_is_active,
            FloatingActive::Yes | FloatingActive::NoButRaised
        ) || self.fullscreen_window_above_top_layer().is_none()
    }

    pub fn store_unmap_snapshot_if_empty(
        &mut self,
        renderer: &mut GlesRenderer,
        xray: Option<&mut Xray>,
        xray_has_blocked_out_layers: bool,
        xray_pos: XrayPos,
        window: &W::Id,
    ) {
        let view_size = self.view_size();
        for (tile, tile_pos) in self.tiles_with_render_positions_mut(false) {
            if tile.window().id() == window {
                let view_pos = Point::from((-tile_pos.x, -tile_pos.y));
                let view_rect = Rectangle::new(view_pos, view_size);
                tile.update_render_elements(false, view_rect);
                let xray_pos = xray_pos.offset(tile_pos);
                tile.store_unmap_snapshot_if_empty(
                    renderer,
                    xray,
                    xray_has_blocked_out_layers,
                    xray_pos,
                );
                return;
            }
        }
    }

    pub fn clear_unmap_snapshot(&mut self, window: &W::Id) {
        for tile in self.tiles_mut() {
            if tile.window().id() == window {
                let _ = tile.take_unmap_snapshot();
                return;
            }
        }
    }

    pub fn start_close_animation_for_window(
        &mut self,
        renderer: &mut GlesRenderer,
        window: &W::Id,
        blocker: TransactionBlocker,
    ) {
        if self.floating.has_window(window) {
            self.floating
                .start_close_animation_for_window(renderer, window, blocker);
        } else {
            self.scrolling
                .start_close_animation_for_window(renderer, window, blocker);
        }
    }

    pub fn start_close_animation_for_tile(
        &mut self,
        renderer: &mut GlesRenderer,
        snapshot: TileRenderSnapshot,
        tile_size: Size<f64, Logical>,
        tile_pos: Point<f64, Logical>,
        blocker: TransactionBlocker,
    ) {
        self.floating
            .start_close_animation_for_tile(renderer, snapshot, tile_size, tile_pos, blocker);
    }

    pub fn start_open_animation(&mut self, id: &W::Id) -> bool {
        self.scrolling.start_open_animation(id) || self.floating.start_open_animation(id)
    }

    fn stage_manager_resolve_activation_target(&self, window: &W::Id) -> W::Id {
        self.stage_manager
            .as_ref()
            .map(|state| state.resolve_activation_target(self, window))
            .unwrap_or_else(|| window.clone())
    }

    fn stage_manager_fix_z_order_for(&mut self, target: &W::Id) {
        if !self.options.layout.stage_manager.is_some() {
            return;
        }
        let fix_z = self
            .stage_manager
            .as_ref()
            .is_some_and(|state| state.is_stage_window(target));
        if fix_z {
            let state = self.stage_manager.take().unwrap();
            state.raise_stage_z_order(self, Some(target));
            self.stage_manager = Some(state);
        }
    }

    pub fn window_under(&self, pos: Point<f64, Logical>) -> Option<(&W, HitType)> {
        // This logic is consistent with tiles_with_render_positions().
        if self.is_floating_visible() {
            if let Some(rv) =
                self.floating
                    .tiles_with_render_positions()
                    .find_map(|(tile, tile_pos)| {
                        let id = tile.window().id();
                        let hit = HitType::hit_tile(tile, tile_pos, pos)?;
                        let parent_is_blocked = self.stage_manager.as_ref().is_some_and(|state| {
                            state.is_stage_window(id)
                                && !state.is_stage_child_of_active(self, id)
                                && state.stage_parent_blocked_by_modal(self, id)
                        });
                        if parent_is_blocked {
                            // Keep the parent in hit-testing so clicks cannot pass through to an
                            // unrelated window, but do not forward surface input to it. Activation
                            // is redirected to the dialog by activate_window().
                            Some((tile.window(), hit.1.to_activate()))
                        } else {
                            Some(hit)
                        }
                    })
            {
                return Some(rv);
            }
        }

        self.scrolling.window_under(pos)
    }

    pub fn resize_edges_under(&self, pos: Point<f64, Logical>) -> Option<ResizeEdge> {
        self.tiles_with_render_positions()
            .find_map(|(tile, tile_pos, visible)| {
                // This logic should be consistent with window_under() in when it returns Some vs.
                // None.
                if !visible {
                    return None;
                }

                let id = tile.window().id();
                if self.stage_manager.as_ref().is_some_and(|state| {
                    state.is_stage_window(id)
                        && !state.is_stage_child_of_active(self, id)
                        && state.stage_parent_blocked_by_modal(self, id)
                }) {
                    return None;
                }

                let pos_within_tile = pos - tile_pos;

                if tile.hit(pos_within_tile).is_some() {
                    let size = tile.tile_size().to_f64();

                    let mut edges = ResizeEdge::empty();
                    if pos_within_tile.x < size.w / 3. {
                        edges |= ResizeEdge::LEFT;
                    } else if 2. * size.w / 3. < pos_within_tile.x {
                        edges |= ResizeEdge::RIGHT;
                    }
                    if pos_within_tile.y < size.h / 3. {
                        edges |= ResizeEdge::TOP;
                    } else if 2. * size.h / 3. < pos_within_tile.y {
                        edges |= ResizeEdge::BOTTOM;
                    }
                    return Some(edges);
                }

                None
            })
    }

    pub fn descendants_added(&mut self, id: &W::Id) -> bool {
        self.floating.descendants_added(id)
    }

    pub fn update_window(&mut self, window: &W::Id, serial: Option<Serial>) {
        if self.floating.update_window(window, serial) {
            if let Some(state) = self.stage_manager.take() {
                super::stage_manager::center_dialog_overlays(self, &state);
                self.stage_manager = Some(state);
            }
        } else {
            self.scrolling.update_window(window, serial);
        }
    }

    pub fn refresh(&mut self, is_active: bool, is_focused: bool) {
        self.scrolling
            .refresh(is_active && !self.floating_is_active.get(), is_focused);
        self.floating
            .refresh(is_active && self.floating_is_active.get(), is_focused);
    }

    pub fn scroll_amount_to_activate(&self, window: &W::Id) -> f64 {
        if self.floating.has_window(window) {
            return 0.;
        }

        self.scrolling.scroll_amount_to_activate(window)
    }

    pub fn is_urgent(&self) -> bool {
        self.windows().any(|win| win.is_urgent())
    }

    /// Remember the size that the user gave to the main window, and its position if asked.
    fn stage_manager_remember_size(&mut self, window: Option<&W::Id>, position: bool) {
        let Some(state) = &self.stage_manager else {
            return;
        };
        let Some(id) = window.or(self.floating.active_window_id()).cloned() else {
            return;
        };
        // Parallel windows always split the stage evenly, and dialogs aren't resized.
        if state.primary_windows() != [id.clone()] {
            return;
        }
        if let Some(size) = self.floating.stage_window_size(&id) {
            self.floating.set_stage_manager_saved_size(&id, size);
            if position {
                self.floating.mark_user_position(&id);
            }
        }
    }

    /// Follow up on a resize action: remember the size and keep the window inside the stage.
    fn stage_manager_after_resize(&mut self, window: Option<&W::Id>) {
        if self.stage_manager.is_some() {
            self.stage_manager_remember_size(window, false);
            self.apply_stage_manager_layout();
        }
    }

    /// Focus the main window, or its dialog.
    fn stage_manager_focus_main(&mut self) {
        let Some(main) = self
            .stage_manager
            .as_ref()
            .and_then(|state| state.primary_windows().first().cloned())
        else {
            return;
        };
        let target = self.stage_manager_resolve_activation_target(&main);
        if self.floating.activate_window(&target) {
            self.floating_is_active = FloatingActive::Yes;
            self.stage_manager_fix_z_order_for(&target);
        }
    }

    pub fn is_stage_manager_strip_window(&self, window: &W::Id) -> bool {
        self.options.layout.stage_manager.is_some()
            && self
                .stage_manager
                .as_ref()
                .is_some_and(|state| state.is_cast_window(window))
    }

    fn stage_manager_max_cast(&self) -> usize {
        self.options
            .layout
            .stage_manager
            .as_ref()
            .map(|c| c.max_cast_groups)
            .unwrap_or(6)
    }

    fn stage_manager_apply_action(&mut self, window: &W::Id, changed: bool) -> bool {
        if !changed {
            return false;
        }

        // After demoting a window, focus the one that took its place.
        let demoted = self
            .stage_manager
            .as_ref()
            .filter(|state| state.is_cast_window(window))
            .and_then(|state| state.primary_windows().first().cloned());
        let window = demoted.as_ref().unwrap_or(window);
        let target = self.stage_manager_resolve_activation_target(window);

        if self.floating.activate_window(&target) {
            self.floating_is_active = FloatingActive::Yes;
        } else if self.scrolling.activate_window(&target) {
            self.floating_is_active = FloatingActive::No;
        }

        self.stage_manager_fix_z_order_for(&target);
        if self
            .options
            .layout
            .stage_manager
            .as_ref()
            .is_some_and(|config| config.auto_hide_stack)
        {
            if let Some(state) = &mut self.stage_manager {
                if state.is_stage_window(&target) {
                    state.hide_stack();
                }
            }
        }
        self.apply_stage_manager_layout();
        true
    }

    pub fn stage_manager_on_parent_changed(&mut self, child: &W::Id) -> bool {
        if self.options.layout.stage_manager.is_none() {
            return false;
        }

        let max_cast = self.stage_manager_max_cast();
        let (changed, is_overlay) = if let Some(mut state) = self.stage_manager.take() {
            let changed = state.on_parent_changed(self, child.clone(), max_cast);
            let is_overlay = state.is_stage_dialog(child);
            self.stage_manager = Some(state);
            (changed, is_overlay)
        } else {
            (false, false)
        };

        if changed {
            self.apply_stage_manager_layout();
            if is_overlay {
                self.activate_window(child);
            }
        }

        changed
    }

    pub fn stage_manager_toggle_main(&mut self, window: &W::Id) -> bool {
        if self.options.layout.stage_manager.is_none() {
            return false;
        }

        let max_cast = self.stage_manager_max_cast();
        let changed = if self.stage_manager.is_some() {
            let mut state = self.stage_manager.take().unwrap();
            let changed = state.toggle_main(self, window, max_cast);
            self.stage_manager = Some(state);
            changed
        } else {
            false
        };
        self.stage_manager_apply_action(window, changed)
    }

    pub fn stage_manager_promote_parallel(&mut self, window: &W::Id) -> bool {
        if self.options.layout.stage_manager.is_none() {
            return false;
        }

        let max_cast = self.stage_manager_max_cast();
        let changed = if self.stage_manager.is_some() {
            let mut state = self.stage_manager.take().unwrap();
            let changed = state.promote_parallel(self, window.clone(), max_cast);
            self.stage_manager = Some(state);
            changed
        } else {
            false
        };
        self.stage_manager_apply_action(window, changed)
    }

    pub fn stage_manager_reset_main_layout(&mut self) -> bool {
        if self.options.layout.stage_manager.is_none() {
            return false;
        }

        if self.stage_manager.is_none() {
            self.stage_manager = Some(super::stage_manager::StageManagerState::from_workspace(
                self,
            ));
        }

        let Some(state) = self.stage_manager.take() else {
            return false;
        };

        let changed = super::stage_manager::reset_main_layout(self, &state);
        self.stage_manager = Some(state);

        if changed {
            self.apply_stage_manager_layout();
        }

        changed
    }

    pub fn stage_manager_promote_cast(&mut self, window: &W::Id) -> bool {
        let stage_switch = if self.options.layout.stage_manager.is_some() {
            let max_cast = self
                .options
                .layout
                .stage_manager
                .as_ref()
                .map(|c| c.max_cast_groups)
                .unwrap_or(6);
            if self.stage_manager.is_some() {
                let mut state = self.stage_manager.take().unwrap();
                let changed = state.promote_cast_to_stage(self, window, max_cast);
                self.stage_manager = Some(state);
                changed
            } else {
                false
            }
        } else {
            false
        };

        let activated = if self.floating.activate_window(window) {
            self.floating_is_active = FloatingActive::Yes;
            true
        } else if self.scrolling.activate_window(window) {
            self.floating_is_active = FloatingActive::No;
            true
        } else {
            false
        };

        if stage_switch && activated {
            if self
                .options
                .layout
                .stage_manager
                .as_ref()
                .is_some_and(|config| config.auto_hide_stack)
            {
                if let Some(state) = &mut self.stage_manager {
                    state.hide_stack();
                }
            }
            self.apply_stage_manager_layout();
        }

        activated
    }

    pub fn activate_window(&mut self, window: &W::Id) -> bool {
        let (target, stage_switch) = if self.options.layout.stage_manager.is_some() {
            let max_cast = self
                .options
                .layout
                .stage_manager
                .as_ref()
                .map(|c| c.max_cast_groups)
                .unwrap_or(6);
            if let Some(mut state) = self.stage_manager.take() {
                let target = state.resolve_activation_target(self, window);
                let changed = state.on_window_activated(self, &target, max_cast);
                self.stage_manager = Some(state);
                (target, changed)
            } else {
                (window.clone(), false)
            }
        } else {
            (window.clone(), false)
        };

        let activated = if self.floating.activate_window(&target) {
            self.floating_is_active = FloatingActive::Yes;
            true
        } else if self.scrolling.activate_window(&target) {
            self.floating_is_active = FloatingActive::No;
            true
        } else {
            false
        };

        if activated {
            self.stage_manager_fix_z_order_for(&target);

            let hid_stack = if self
                .options
                .layout
                .stage_manager
                .as_ref()
                .is_some_and(|config| config.auto_hide_stack)
            {
                self.stage_manager
                    .as_mut()
                    .is_some_and(|state| state.is_stage_window(&target) && state.hide_stack())
            } else {
                false
            };

            if self
                .stage_manager
                .as_ref()
                .is_some_and(|state| state.is_stage_window(&target))
            {
                self.stage_manager_clear_interaction();
            }

            if stage_switch || hid_stack {
                self.apply_stage_manager_layout();
            } else if self
                .stage_manager
                .as_ref()
                .is_some_and(|state| state.is_cast_window(&target))
            {
                self.stage_manager_follow_focus();
            }
        }

        activated
    }

    pub fn activate_window_without_raising(&mut self, window: &W::Id) -> bool {
        let target = self.stage_manager_resolve_activation_target(window);

        if self.options.layout.stage_manager.is_some() {
            if let Some(state) = &mut self.stage_manager {
                state.on_cast_focused_passive(&target);
            }
        }

        let activated = if self.floating.activate_window_without_raising(&target) {
            self.floating_is_active = FloatingActive::Yes;
            true
        } else if self.scrolling.activate_window(&target) {
            self.floating_is_active = match self.floating_is_active {
                FloatingActive::No => FloatingActive::No,
                FloatingActive::NoButRaised => FloatingActive::NoButRaised,
                FloatingActive::Yes => FloatingActive::NoButRaised,
            };
            true
        } else {
            false
        };

        if activated {
            self.stage_manager_fix_z_order_for(&target);

            let hid_stack = if self
                .options
                .layout
                .stage_manager
                .as_ref()
                .is_some_and(|config| config.auto_hide_stack)
            {
                self.stage_manager
                    .as_mut()
                    .is_some_and(|state| state.is_stage_window(&target) && state.hide_stack())
            } else {
                false
            };

            if self
                .stage_manager
                .as_ref()
                .is_some_and(|state| state.is_stage_window(&target))
            {
                self.stage_manager_clear_interaction();
            }
            if hid_stack {
                self.apply_stage_manager_layout();
            }
        }

        activated
    }

    pub(super) fn scrolling_insert_position(&self, pos: Point<f64, Logical>) -> InsertPosition {
        self.scrolling.insert_position(pos)
    }

    pub(super) fn insert_hint_area(
        &self,
        position: InsertPosition,
    ) -> Option<Rectangle<f64, Logical>> {
        self.scrolling.insert_hint_area(position)
    }

    pub fn view_offset_gesture_begin(&mut self, is_touchpad: bool) {
        self.scrolling.view_offset_gesture_begin(is_touchpad);
    }

    pub fn view_offset_gesture_update(
        &mut self,
        delta_x: f64,
        timestamp: Duration,
        is_touchpad: bool,
    ) -> Option<bool> {
        self.scrolling
            .view_offset_gesture_update(delta_x, timestamp, is_touchpad)
    }

    pub fn view_offset_gesture_end(&mut self, is_touchpad: Option<bool>) -> bool {
        self.scrolling.view_offset_gesture_end(is_touchpad)
    }

    pub fn dnd_scroll_gesture_begin(&mut self) {
        self.scrolling.dnd_scroll_gesture_begin();
    }

    pub fn dnd_scroll_gesture_scroll(&mut self, pos: Point<f64, Logical>, speed: f64) -> bool {
        let config = &self.options.gestures.dnd_edge_view_scroll;
        let trigger_width = config.trigger_width;

        // This working area intentionally does not include extra struts from Options.
        let x = pos.x - self.working_area.loc.x;
        let width = self.working_area.size.w;

        let x = x.clamp(0., width);
        let trigger_width = trigger_width.clamp(0., width / 2.);

        let delta = if x < trigger_width {
            -(trigger_width - x)
        } else if width - x < trigger_width {
            trigger_width - (width - x)
        } else {
            0.
        };

        let delta = if trigger_width < 0.01 {
            // Sanity check for trigger-width 0 or small window sizes.
            0.
        } else {
            // Normalize to [0, 1].
            delta / trigger_width
        };
        let delta = delta * speed;

        self.scrolling.dnd_scroll_gesture_scroll(delta)
    }

    pub fn dnd_scroll_gesture_end(&mut self) {
        self.scrolling.dnd_scroll_gesture_end();
    }

    pub fn interactive_resize_begin(&mut self, window: W::Id, edges: ResizeEdge) -> bool {
        if self.floating.has_window(&window) {
            self.floating.interactive_resize_begin(window, edges)
        } else {
            self.scrolling.interactive_resize_begin(window, edges)
        }
    }

    pub fn interactive_resize_update(
        &mut self,
        window: &W::Id,
        delta: Point<f64, Logical>,
    ) -> bool {
        if self.floating.has_window(window) {
            let rv = self.floating.interactive_resize_update(window, delta);
            if rv {
                self.stage_manager_remember_size(Some(window), true);
            }
            rv
        } else {
            self.scrolling.interactive_resize_update(window, delta)
        }
    }

    pub fn interactive_resize_end(&mut self, window: Option<&W::Id>) {
        if let Some(window) = window {
            if self.floating.has_window(window) {
                self.floating.interactive_resize_end(Some(window));
            } else {
                self.scrolling.interactive_resize_end(Some(window));
            }
        } else {
            self.floating.interactive_resize_end(None);
            self.scrolling.interactive_resize_end(None);
        }
    }

    pub fn stage_manager_cross_monitor_drop(&mut self, window: &W::Id) -> bool {
        let Some(config) = self.options.layout.stage_manager.clone() else {
            return false;
        };

        if self.stage_manager.is_none() {
            self.stage_manager = Some(super::stage_manager::StageManagerState::from_workspace(
                self,
            ));
        }

        let Some(mut state) = self.stage_manager.take() else {
            return false;
        };

        let changed =
            super::stage_manager::cross_monitor_move_finish(self, &config, &mut state, window);
        self.stage_manager = Some(state);
        self.stage_manager_sync_active(Some(window));
        self.activate_window(window);
        changed
    }

    pub fn stage_manager_strip_drag_end(
        &mut self,
        window: &W::Id,
        pointer: Point<f64, Logical>,
    ) -> bool {
        let Some(config) = self.options.layout.stage_manager.clone() else {
            return false;
        };
        let Some(mut state) = self.stage_manager.take() else {
            return false;
        };
        let changed =
            super::stage_manager::strip_drag_end(self, &config, &mut state, window, pointer);
        self.stage_manager = Some(state);
        if changed {
            if self.is_stage_manager_strip_window(window) {
                // Activating the window would promote it right back.
                self.stage_manager_focus_main();
            } else {
                self.activate_window(window);
            }
        }
        let active = self.active_window().map(|win| win.id().clone());
        self.stage_manager_sync_active(active.as_ref());
        changed
    }

    pub fn floating_is_active(&self) -> bool {
        self.floating_is_active.get()
    }

    pub fn floating_logical_to_size_frac(
        &self,
        logical_pos: Point<f64, Logical>,
    ) -> Point<f64, SizeFrac> {
        self.floating.logical_to_size_frac(logical_pos)
    }

    pub(super) fn set_floating_inactive(&mut self) {
        self.floating_is_active = FloatingActive::No;
    }

    fn stage_manager_try_focus_neighbor(
        &mut self,
        direction: super::stage_manager::FocusDirection,
    ) -> bool {
        let Some(config) = self.options.layout.stage_manager.clone() else {
            return false;
        };
        let Some(mut state) = self.stage_manager.take() else {
            return false;
        };
        let Some(id) = super::stage_manager::try_focus_neighbor(self, &state, &config, direction)
        else {
            self.stage_manager = Some(state);
            return false;
        };
        if config.auto_hide_stack && state.is_cast_window(&id) {
            state.reveal_stack();
        }
        let target = state.resolve_activation_target(self, &id);
        self.stage_manager = Some(state);
        if let Some(state) = &mut self.stage_manager {
            state.on_cast_focused_passive(&target);
        }
        self.floating.activate_window(&target);
        self.stage_manager_fix_z_order_for(&target);
        self.stage_manager_follow_focus();
        true
    }

    fn stage_manager_follow_focus(&mut self) {
        if self.options.layout.stage_manager.is_some() && self.stage_manager.is_some() {
            let active = self.active_window().map(|w| w.id().clone());
            if let Some(state) = &mut self.stage_manager {
                if self
                    .options
                    .layout
                    .stage_manager
                    .as_ref()
                    .is_some_and(|config| config.auto_hide_stack)
                {
                    if active.as_ref().is_some_and(|id| state.is_cast_window(id)) {
                        state.reveal_stack();
                    } else if active.as_ref().is_some_and(|id| state.is_stage_window(id)) {
                        state.hide_stack();
                    }
                }
            }
            self.apply_stage_manager_layout();
        }
    }

    fn apply_stage_manager_layout(&mut self) {
        let Some(config) = self.options.layout.stage_manager.clone() else {
            return;
        };

        if self.stage_manager.is_none() {
            self.stage_manager = Some(super::stage_manager::StageManagerState::from_workspace(
                self,
            ));
        }

        let active = self.active_window().map(|win| win.id().clone());
        let mut state = self.stage_manager.take().unwrap();
        super::stage_manager::apply(self, &config, &mut state);
        self.stage_manager = Some(state);
        self.stage_manager_sync_active(active.as_ref());
    }

    /// Update which layout is active after tiles moved from scrolling to floating, keeping
    /// `active` focused.
    fn stage_manager_sync_active(&mut self, active: Option<&W::Id>) {
        if active.is_some_and(|id| self.floating.activate_window_without_raising(id)) {
            self.floating_is_active = FloatingActive::Yes;
        } else if self.floating.is_empty() {
            self.floating_is_active = FloatingActive::No;
        } else if self.scrolling.is_empty() {
            self.floating_is_active = FloatingActive::Yes;
        }
    }

    pub fn refresh_stage_manager_layout(&mut self) {
        if self.options.layout.stage_manager.is_some() {
            self.apply_stage_manager_layout();
        }
    }

    pub fn stage_manager_pointer_motion(&mut self, point: Point<f64, Logical>) -> bool {
        let Some(config) = self.options.layout.stage_manager.clone() else {
            return false;
        };
        let Some(mut state) = self.stage_manager.take() else {
            return false;
        };
        let changed = super::stage_manager::pointer_motion(self, &config, &mut state, point);
        self.stage_manager = Some(state);
        changed
    }

    pub fn stage_manager_scroll(&mut self, point: Point<f64, Logical>, delta_y: f64) -> bool {
        let Some(config) = self.options.layout.stage_manager.clone() else {
            return false;
        };
        if !self
            .stage_manager
            .as_ref()
            .is_some_and(|state| state.stack_visible(&config))
            || !super::stage_manager::pointer_in_stack_area(
                point,
                self.view_rect(),
                self.working_area(),
                &config,
            )
        {
            return false;
        }
        let Some(mut state) = self.stage_manager.take() else {
            return false;
        };
        let changed = super::stage_manager::scroll_cast(self, &config, &mut state, delta_y);
        self.stage_manager = Some(state);
        changed
    }

    pub(crate) fn stage_manager_stack_by_app(&self) -> bool {
        self.options
            .layout
            .stage_manager
            .as_ref()
            .is_some_and(|c| c.stack_by_app)
    }

    pub(crate) fn window_stack_group_key(&self, id: &W::Id) -> String {
        if !self.stage_manager_stack_by_app() {
            return format!("{id:?}");
        }

        self.windows()
            .find(|w| w.id() == id)
            .and_then(|w| w.stage_manager_stack_key())
            .unwrap_or_else(|| format!("{id:?}"))
    }

    pub fn working_area(&self) -> Rectangle<f64, Logical> {
        self.working_area
    }

    pub(super) fn view_rect(&self) -> Rectangle<f64, Logical> {
        Rectangle::from_size(self.view_size)
    }

    pub fn layout_config(&self) -> Option<&niri_config::LayoutPart> {
        self.layout_config.as_ref()
    }

    pub fn scrolling(&self) -> &ScrollingSpace<W> {
        &self.scrolling
    }

    pub fn scrolling_mut(&mut self) -> &mut ScrollingSpace<W> {
        &mut self.scrolling
    }

    pub fn floating(&self) -> &FloatingSpace<W> {
        &self.floating
    }

    #[cfg(test)]
    pub fn verify_invariants(&self, move_win_id: Option<&W::Id>) {
        use approx::assert_abs_diff_eq;

        let scale = self.scale.fractional_scale();
        assert!(scale > 0.);
        assert!(scale.is_finite());

        let options = Options::clone(&self.base_options)
            .with_merged_layout(self.layout_config.as_ref())
            .adjusted_for_scale(scale);
        assert_eq!(
            &*self.options, &options,
            "options must be base options adjusted for scale"
        );

        assert!(self.view_size.w > 0.);
        assert!(self.view_size.h > 0.);

        assert_eq!(self.background_buffer.size(), self.view_size);
        assert_eq!(
            self.background_buffer.color().components(),
            options.layout.background_color.to_array_unpremul(),
        );

        assert_eq!(self.view_size, self.scrolling.view_size());
        assert_eq!(self.working_area, self.scrolling.parent_area());
        assert_eq!(&self.clock, self.scrolling.clock());
        assert!(Rc::ptr_eq(&self.options, self.scrolling.options()));
        self.scrolling.verify_invariants();

        assert_eq!(self.view_size, self.floating.view_size());
        assert_eq!(self.working_area, self.floating.working_area());
        assert_eq!(&self.clock, self.floating.clock());
        assert!(Rc::ptr_eq(&self.options, self.floating.options()));
        self.floating.verify_invariants();

        if self.floating.is_empty() {
            assert!(
                !self.floating_is_active.get(),
                "when floating is empty it must never be active"
            );
        } else if self.scrolling.is_empty() {
            assert!(
                self.floating_is_active.get(),
                "when scrolling is empty but floating isn't, floating should be active"
            );
        }

        for (tile, tile_pos, visible) in self.tiles_with_render_positions() {
            if Some(tile.window().id()) != move_win_id {
                assert_eq!(tile.interactive_move_offset, Point::from((0., 0.)));
            }

            let rounded_pos = tile_pos.to_physical_precise_round(scale).to_logical(scale);

            // Tile positions must be rounded to physical pixels.
            assert_abs_diff_eq!(tile_pos.x, rounded_pos.x, epsilon = 1e-5);
            assert_abs_diff_eq!(tile_pos.y, rounded_pos.y, epsilon = 1e-5);

            if let Some(alpha) = &tile.alpha_animation {
                let anim = &alpha.anim;
                if visible {
                    assert_eq!(anim.to(), 1., "visible tiles can animate alpha only to 1");
                }

                assert!(
                    !alpha.hold_after_done,
                    "tiles in the layout cannot have held alpha animation"
                );
            }
        }
    }
}

pub(super) fn compute_working_area(output: &Output) -> Rectangle<f64, Logical> {
    layer_map_for_output(output).non_exclusive_zone().to_f64()
}

fn compute_workspace_shadow_config(
    config: niri_config::WorkspaceShadow,
    view_size: Size<f64, Logical>,
) -> niri_config::Shadow {
    // Gaps between workspaces are a multiple of the view height, so shadow settings should also be
    // normalized to the view height to prevent them from overlapping on lower resolutions.
    let norm = view_size.h / 1080.;

    let mut config = niri_config::Shadow::from(config);
    config.softness *= norm;
    config.spread *= norm;
    config.offset.x.0 *= norm;
    config.offset.y.0 *= norm;

    config
}

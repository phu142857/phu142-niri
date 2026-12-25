//! Stage Manager layout mode (macOS-style).
//!
//! Windows are organized into groups: one **active** group on the stage and up to N **cast**
//! groups shown as single live thumbnails in a strip (macOS-style). The strip can be placed on
//! any screen edge via `stack-position`. Additional groups are kept in **hidden** overflow.

use std::collections::HashMap;
use std::time::Duration;

use niri_config::{StackPosition, StageManagerConfig};
use smithay::utils::{Logical, Point, Rectangle, Size};

use super::workspace::Workspace;
use super::LayoutElement;
use crate::utils::id::IdCounter;
use crate::utils::transaction::Transaction;

static GROUP_ID_COUNTER: IdCounter = IdCounter::new();

/// Hit-test padding around cast thumbnails.
const CAST_HIT_PADDING: f64 = 8.;

/// Mouse wheel scroll speed multiplier for the cast stack.
const STACK_SCROLL_MOUSE_FACTOR: f64 = 3.0;

/// Maximum windows shown on stage after explicit drag-merge.
const MAX_PARALLEL_STAGE: usize = 2;

/// Directional focus request from keyboard navigation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FocusDirection {
    Up,
    Down,
    Left,
    Right,
}

/// A group of windows sharing a cast stack slot (typically same app).
#[derive(Debug)]
pub struct StageGroup<W: LayoutElement> {
    pub id: u64,
    /// Windows in this group; front (`[0]`) is shown as the cast thumbnail.
    pub windows: Vec<W::Id>,
}

impl<W: LayoutElement> StageGroup<W> {
    fn new(window: W::Id) -> Self {
        Self {
            id: GROUP_ID_COUNTER.next(),
            windows: vec![window],
        }
    }

    fn contains(&self, id: &W::Id) -> bool {
        self.windows.iter().any(|w| w == id)
    }

    fn remove(&mut self, id: &W::Id) -> bool {
        let len_before = self.windows.len();
        self.windows.retain(|w| w != id);
        self.windows.len() != len_before
    }

    fn bring_to_front(&mut self, id: &W::Id) {
        if let Some(idx) = self.windows.iter().position(|w| w == id) {
            if idx != 0 {
                let win = self.windows.remove(idx);
                self.windows.insert(0, win);
            }
        }
    }
}

/// Layout metadata for a cast thumbnail slot.
#[derive(Debug)]
pub struct CastGroupLayout {
    pub rect: Rectangle<f64, Logical>,
}

/// Tracks stage manager groups and layout state.
#[derive(Debug)]
pub struct StageManagerState<W: LayoutElement> {
    /// Group currently displayed on the stage.
    pub active_group: Option<StageGroup<W>>,
    /// Recently used cast groups (newest first), capped by config.
    pub cast_groups: Vec<StageGroup<W>>,
    /// Groups displaced when cast exceeds `max_cast_groups`.
    pub hidden_groups: Vec<StageGroup<W>>,
    /// Vertical scroll offset when cast groups overflow the strip height.
    pub cast_scroll_offset: f64,
    /// Focused window at the time of the last manual scroll. The strip doesn't scroll back to it.
    scrolled_away_from: Option<W::Id>,
    /// Hovered cast group index.
    pub hovered_cast: Option<usize>,
    /// Cast group index (keyboard focus) tracked for auto-use-as-main.
    interaction_target: Option<usize>,
    /// When [interaction_target] was last set.
    interaction_since: Option<Duration>,
    /// Cached layout for pointer hit-testing.
    pub cast_group_layouts: Vec<CastGroupLayout>,
    /// Cast windows that skip immediate promotion on the first explicit activation (click).
    /// Cleared on passive focus or when the auto-use-as-main dwell timer starts.
    new_cast_windows: Vec<W::Id>,
    /// Stage window temporarily removed from the layout during an interactive move.
    interactive_move_stage: Option<W::Id>,
    /// Dialogs overlaid on their parent while both remain on the stage.
    stage_dialog_parents: Vec<(W::Id, W::Id)>,
    /// Whether an auto-hidden cast strip is currently revealed.
    stack_revealed: bool,
    /// Start of the pointer dwell in the edge reveal zone.
    stack_reveal_since: Option<Duration>,
    /// Start of the pointer dwell outside the revealed cast strip.
    stack_dismiss_since: Option<Duration>,
}

impl<W: LayoutElement> StageManagerState<W> {
    pub fn new() -> Self {
        Self {
            active_group: None,
            cast_groups: Vec::new(),
            hidden_groups: Vec::new(),
            cast_scroll_offset: 0.,
            scrolled_away_from: None,
            hovered_cast: None,
            interaction_target: None,
            interaction_since: None,
            cast_group_layouts: Vec::new(),
            new_cast_windows: Vec::new(),
            interactive_move_stage: None,
            stage_dialog_parents: Vec::new(),
            stack_revealed: false,
            stack_reveal_since: None,
            stack_dismiss_since: None,
        }
    }

    pub fn stack_visible(&self, config: &StageManagerConfig) -> bool {
        !config.auto_hide_stack || self.stack_revealed
    }

    pub fn reveal_stack(&mut self) -> bool {
        self.stack_reveal_since = None;
        self.stack_dismiss_since = None;
        if self.stack_revealed {
            return false;
        }
        self.stack_revealed = true;
        true
    }

    pub fn hide_stack(&mut self) -> bool {
        self.stack_reveal_since = None;
        self.stack_dismiss_since = None;
        self.hovered_cast = None;
        if !self.stack_revealed {
            return false;
        }
        self.stack_revealed = false;
        true
    }

    pub fn auto_hide_timer_active(&self, config: &StageManagerConfig) -> bool {
        config.auto_hide_stack
            && (self.stack_reveal_since.is_some() || self.stack_dismiss_since.is_some())
    }

    pub fn begin_interactive_move_stage(&mut self, id: W::Id) {
        self.interactive_move_stage = Some(id);
        self.clear_auto_use_as_main_timer();
        self.clear_pointer_hover();
    }

    pub fn end_interactive_move_stage(&mut self) {
        self.interactive_move_stage = None;
        self.clear_auto_use_as_main_timer();
    }

    pub fn is_interactive_move_of(&self, id: &W::Id) -> bool {
        self.interactive_move_stage.as_ref() == Some(id)
    }

    fn should_defer_promote(&self, id: &W::Id) -> bool {
        self.new_cast_windows.iter().any(|w| w == id)
    }

    /// Drop the one-shot click deferral for a cast window (does not promote).
    pub fn consume_promote_defer(&mut self, id: &W::Id) {
        self.new_cast_windows.retain(|w| w != id);
    }

    /// Cast received focus without an explicit activation request (e.g. focus-follows-mouse).
    pub fn on_cast_focused_passive(&mut self, id: &W::Id) {
        if self.is_cast_window(id) {
            let target_id = self.cast_group_front_for(id).unwrap_or_else(|| id.clone());
            self.consume_promote_defer(&target_id);
        }
    }

    pub fn auto_use_as_main_timer_active(&self, config: &StageManagerConfig) -> bool {
        config.auto_use_as_main && self.interaction_target.is_some()
    }

    pub fn clear_auto_use_as_main_timer(&mut self) {
        self.interaction_target = None;
        self.interaction_since = None;
    }

    pub fn clear_pointer_hover(&mut self) {
        self.hovered_cast = None;
    }

    fn cast_index_for(&self, id: &W::Id) -> Option<usize> {
        self.cast_groups
            .iter()
            .position(|g| g.contains(id))
            .or_else(|| {
                self.hidden_groups
                    .iter()
                    .position(|g| g.contains(id))
                    .map(|idx| self.cast_groups.len() + idx)
            })
    }

    pub fn from_workspace(workspace: &Workspace<W>) -> Self {
        let mut state = Self::new();
        let window_ids: Vec<W::Id> = workspace.windows().map(|w| w.id().clone()).collect();
        if window_ids.is_empty() {
            return state;
        }

        let groups = build_groups_from_windows(workspace, &window_ids);
        let active_id = workspace
            .active_window()
            .map(|w| w.id().clone())
            .unwrap_or_else(|| window_ids[0].clone());

        for group in groups {
            if group.contains(&active_id) {
                state.active_group = Some(StageGroup::new(active_id.clone()));
                let siblings: Vec<W::Id> = group
                    .windows
                    .into_iter()
                    .filter(|w| w != &active_id)
                    .collect();
                if !siblings.is_empty() {
                    state.cast_groups.push(StageGroup {
                        id: group.id,
                        windows: siblings,
                    });
                }
            } else {
                state.cast_groups.push(group);
            }
        }

        if state.active_group.is_none() {
            if !state.cast_groups.is_empty() {
                let group = state.cast_groups.remove(0);
                if let Some(id) = group.windows.first().cloned() {
                    state.active_group = Some(StageGroup::new(id));
                    if group.windows.len() > 1 {
                        state.cast_groups.insert(
                            0,
                            StageGroup {
                                id: group.id,
                                windows: group.windows.into_iter().skip(1).collect(),
                            },
                        );
                    }
                }
            }
        }

        state
    }

    /// Whether [id] is a dialog opening on a window currently on the stage.
    pub fn is_stage_child_of_active(&self, workspace: &Workspace<W>, id: &W::Id) -> bool {
        self.stage_parent_on_stage(workspace, id).is_some()
    }

    /// Whether an as-yet-unmapped window is a child of a window currently on the stage.
    pub fn is_window_child_of_active(&self, workspace: &Workspace<W>, child: &W) -> bool {
        self.stage_parent_on_stage_for_window(workspace, child)
            .is_some()
    }

    pub fn is_stage_dialog(&self, id: &W::Id) -> bool {
        self.stage_dialog_parents
            .iter()
            .any(|(dialog, _)| dialog == id)
    }

    fn stage_parent_on_stage(&self, workspace: &Workspace<W>, id: &W::Id) -> Option<W::Id> {
        let child = workspace.windows().find(|w| w.id() == id)?;
        self.stage_parent_on_stage_for_window(workspace, child)
    }

    fn stage_parent_on_stage_for_window(
        &self,
        workspace: &Workspace<W>,
        child: &W,
    ) -> Option<W::Id> {
        let active = self.active_group.as_ref()?;
        for parent_id in &active.windows {
            if parent_id == child.id() {
                continue;
            }
            let Some(parent) = workspace.windows().find(|w| w.id() == parent_id) else {
                continue;
            };
            if child.is_child_of(parent) {
                return Some(parent_id.clone());
            }
        }
        None
    }

    fn stage_parent_of(&self, workspace: &Workspace<W>, id: &W::Id) -> Option<W::Id> {
        let child = workspace.windows().find(|w| w.id() == id)?;
        for parent_id in self.all_managed_windows() {
            if &parent_id == id {
                continue;
            }
            let Some(parent) = workspace.windows().find(|w| w.id() == &parent_id) else {
                continue;
            };
            if child.is_child_of(parent) {
                return Some(parent_id);
            }
        }
        None
    }

    /// Topmost modal overlay child of [parent_id] on the stage, if any.
    pub fn stage_modal_overlay_for_parent(
        &self,
        workspace: &Workspace<W>,
        parent_id: &W::Id,
    ) -> Option<W::Id> {
        let active = self.active_group.as_ref()?;
        active
            .windows
            .iter()
            .rev()
            .find(|child_id| self.stage_parent_of(workspace, child_id).as_ref() == Some(parent_id))
            .cloned()
    }

    pub fn has_stage_modal_overlay(&self, _workspace: &Workspace<W>) -> bool {
        !self.stage_dialog_parents.is_empty()
    }

    /// Whether [parent_id] has a modal overlay and must not receive pointer input.
    pub fn stage_parent_blocked_by_modal(
        &self,
        workspace: &Workspace<W>,
        parent_id: &W::Id,
    ) -> bool {
        self.stage_modal_overlay_for_parent(workspace, parent_id)
            .is_some()
    }

    /// Redirect activation from a stage parent to its open modal overlay.
    pub fn resolve_activation_target(&self, workspace: &Workspace<W>, id: &W::Id) -> W::Id {
        self.stage_modal_overlay_for_parent(workspace, id)
            .unwrap_or_else(|| id.clone())
    }

    /// A child window gained an xdg parent after mapping.
    pub fn on_parent_changed(
        &mut self,
        workspace: &mut Workspace<W>,
        id: W::Id,
        max_cast: usize,
    ) -> bool {
        if let Some(parent_id) = self.stage_parent_of(workspace, &id) {
            // The child took over the stage before it was known to be a dialog. Bring back the
            // parent and show the child above it.
            let took_over = self.primary_windows() == [id.clone()];
            if took_over && self.is_cast_window(&parent_id) {
                self.set_stage_single(workspace, parent_id.clone(), max_cast);
                workspace.floating.clear_stage_manager_default_layout(&id);
                workspace.floating.restore_stage_natural_size(&id);
            }

            if self.is_stage_window(&parent_id) {
                self.open_stage_dialog(workspace, id, parent_id, max_cast);
                return true;
            }
        }

        // The child was detached from its stage parent, or reparented to a window outside the
        // stage. Stop treating it as an overlay and put it through normal Stage Manager grouping.
        if !self.is_stage_dialog(&id) {
            return false;
        }
        self.stage_dialog_parents
            .retain(|(dialog, _)| dialog != &id);
        if let Some(active) = &mut self.active_group {
            active.remove(&id);
        }
        let key = workspace.window_stack_group_key(&id);
        self.insert_into_cast(workspace, id, key);
        self.enforce_cast_limit(max_cast);
        true
    }

    /// Keep the parent on the stage and show the dialog as an overlay above it.
    fn open_stage_dialog(
        &mut self,
        workspace: &mut Workspace<W>,
        dialog_id: W::Id,
        parent_id: W::Id,
        max_cast: usize,
    ) {
        self.new_cast_windows.retain(|w| w != &dialog_id);
        Self::remove_from_group_list(&mut self.cast_groups, &dialog_id);
        Self::remove_from_group_list(&mut self.hidden_groups, &dialog_id);

        self.stage_dialog_parents
            .retain(|(dialog, _)| dialog != &dialog_id);
        self.stage_dialog_parents
            .push((dialog_id.clone(), parent_id));

        if let Some(active) = &mut self.active_group {
            active.remove(&dialog_id);
            active.windows.push(dialog_id.clone());
        }
        workspace.floating.clear_stage_manager_thumb(&dialog_id);
        self.enforce_cast_limit(max_cast);
    }

    pub(super) fn raise_stage_z_order(&self, workspace: &mut Workspace<W>, active: Option<&W::Id>) {
        raise_stage_group_z_order(workspace, self, active);
    }

    /// Handle a new window. It becomes main if `take_stage` is set or the stage is empty, and goes
    /// to the cast strip otherwise.
    pub fn on_window_added(
        &mut self,
        workspace: &mut Workspace<W>,
        id: W::Id,
        take_stage: bool,
        max_cast: usize,
    ) {
        if self.active_group.is_none()
            && self.cast_groups.is_empty()
            && self.hidden_groups.is_empty()
        {
            self.active_group = Some(StageGroup::new(id));
            return;
        }

        if self.is_stage_window(&id) {
            if let Some(active) = &mut self.active_group {
                active.bring_to_front(&id);
            }
            // A stage window reaches this branch when an interactive move removes and reinserts
            // its tile. Remember the drop location before layout is applied again.
            if !self.parallel_stage_active() {
                workspace.floating.mark_user_position(&id);
            }
            return;
        }

        if let Some(parent_id) = self.stage_parent_on_stage(workspace, &id) {
            self.open_stage_dialog(workspace, id, parent_id, max_cast);
            return;
        }

        if !take_stage {
            let key = workspace.window_stack_group_key(&id);
            self.insert_into_cast(workspace, id, key);
            self.enforce_cast_limit(max_cast);
            return;
        }

        // A newly opened top-level window becomes the sole Main immediately. The previous Main
        // is parked in the cast strip with its geometry saved, matching normal app-launch focus
        // behavior instead of making the user promote the new window manually.
        self.new_cast_windows.retain(|w| w != &id);
        self.set_stage_single(workspace, id, max_cast);
        self.clear_auto_use_as_main_timer();
        self.clear_pointer_hover();
    }

    pub fn on_window_removed(
        &mut self,
        _workspace: &mut Workspace<W>,
        id: &W::Id,
        max_cast: usize,
    ) {
        if self.interactive_move_stage.as_ref() == Some(id) {
            return;
        }

        // If a parent disappears before its dialogs, stop treating those dialogs as overlays so
        // they remain valid primary stage windows until the client destroys them too.
        self.stage_dialog_parents
            .retain(|(dialog, parent)| dialog != id && parent != id);

        self.new_cast_windows.retain(|w| w != id);
        if let Some(group) = &mut self.active_group {
            if group.remove(id) && group.windows.is_empty() {
                self.active_group = None;
            }
        }

        Self::remove_from_group_list(&mut self.cast_groups, id);
        Self::remove_from_group_list(&mut self.hidden_groups, id);

        if self.active_group.is_none() {
            self.active_group = self.take_next_from_strip().map(StageGroup::new);
        }

        self.enforce_cast_limit(max_cast);

        if let Some(hovered) = self.hovered_cast {
            if hovered >= self.total_strip_groups() {
                self.hovered_cast = None;
            }
        }
    }

    /// Take the most recently used window out of the strip.
    fn take_next_from_strip(&mut self) -> Option<W::Id> {
        let id = self
            .cast_groups
            .iter()
            .chain(self.hidden_groups.iter())
            .find_map(|group| group.windows.first().cloned())?;
        Self::remove_from_group_list(&mut self.cast_groups, &id);
        Self::remove_from_group_list(&mut self.hidden_groups, &id);
        Some(id)
    }

    /// Stage windows excluding dialogs.
    pub fn primary_windows(&self) -> Vec<W::Id> {
        self.active_group
            .iter()
            .flat_map(|group| &group.windows)
            .filter(|id| !self.is_stage_dialog(id))
            .cloned()
            .collect()
    }

    /// Focus a cast window without promoting it to the stage (used for newly opened windows).
    pub fn on_window_activated(
        &mut self,
        workspace: &mut Workspace<W>,
        id: &W::Id,
        max_cast: usize,
    ) -> bool {
        if self.is_stage_window(id) {
            return false;
        }

        let target_id = self.cast_group_front_for(id).unwrap_or_else(|| id.clone());

        if self.should_defer_promote(&target_id) {
            self.consume_promote_defer(&target_id);
            return false;
        }

        self.promote_cast_to_stage(workspace, id, max_cast)
    }

    fn cast_group_front_for(&self, id: &W::Id) -> Option<W::Id> {
        for group in self.cast_groups.iter().chain(self.hidden_groups.iter()) {
            if group.contains(id) {
                return group.windows.first().cloned();
            }
        }
        None
    }

    /// Explicitly move a cast thumbnail onto the stage (click, task switcher, etc.).
    pub fn promote_cast_to_stage(
        &mut self,
        workspace: &mut Workspace<W>,
        id: &W::Id,
        max_cast: usize,
    ) -> bool {
        if self.is_stage_window(id) {
            return false;
        }

        let target_id = self.cast_group_front_for(id).unwrap_or_else(|| id.clone());

        self.new_cast_windows.retain(|w| w != &target_id);

        if let Some(cast_idx) = self.cast_groups.iter().position(|g| g.contains(&target_id)) {
            self.cast_groups[cast_idx].remove(&target_id);
            if self.cast_groups[cast_idx].windows.is_empty() {
                self.cast_groups.remove(cast_idx);
            }
        } else if let Some(hidden_idx) = self
            .hidden_groups
            .iter()
            .position(|g| g.contains(&target_id))
        {
            self.hidden_groups[hidden_idx].remove(&target_id);
            if self.hidden_groups[hidden_idx].windows.is_empty() {
                self.hidden_groups.remove(hidden_idx);
            }
        } else {
            return false;
        }

        self.set_stage_single(workspace, target_id, max_cast);
        true
    }

    /// Win+G: promote the focused app to sole main, or demote it back to the cast strip.
    pub fn toggle_main(
        &mut self,
        workspace: &mut Workspace<W>,
        id: &W::Id,
        max_cast: usize,
    ) -> bool {
        // A window can't leave the stage from under its dialog.
        if self.is_stage_window(id) && self.has_stage_modal_overlay(workspace) {
            return false;
        }

        let target_id = self.cast_group_front_for(id).unwrap_or_else(|| id.clone());

        if self.is_cast_window(&target_id) {
            self.set_stage_single(workspace, target_id, max_cast);
            return true;
        }

        if self.is_stage_window(&target_id) {
            if self
                .active_group
                .as_ref()
                .is_some_and(|g| g.windows.len() == 1 && g.windows[0] == target_id)
            {
                return self.on_window_dragged_to_cast(workspace, target_id, max_cast);
            }

            self.set_stage_single(workspace, target_id, max_cast);
            return true;
        }

        false
    }

    /// Win+Shift+G: show the focused cast app in parallel on stage (max 2).
    pub fn promote_parallel(
        &mut self,
        workspace: &mut Workspace<W>,
        id: W::Id,
        max_cast: usize,
    ) -> bool {
        if self.is_stage_window(&id) {
            return false;
        }

        let target_id = self.cast_group_front_for(&id).unwrap_or(id);

        if !self.is_cast_window(&target_id) {
            return false;
        }

        self.on_window_dragged_to_stage(workspace, target_id, max_cast)
    }

    /// Drag a cast window onto the stage: merge into the active group (max 2 on stage).
    pub fn on_window_dragged_to_stage(
        &mut self,
        workspace: &mut Workspace<W>,
        id: W::Id,
        max_cast: usize,
    ) -> bool {
        if self.is_stage_window(&id) {
            return false;
        }

        Self::remove_from_group_list(&mut self.cast_groups, &id);
        Self::remove_from_group_list(&mut self.hidden_groups, &id);

        let mut demoted = Vec::new();
        if let Some(active) = &mut self.active_group {
            let dialogs = &self.stage_dialog_parents;
            let is_primary = |win: &W::Id| !dialogs.iter().any(|(dialog, _)| dialog == win);
            while active.windows.iter().filter(|win| is_primary(win)).count() >= MAX_PARALLEL_STAGE
            {
                let last = active.windows.iter().rposition(is_primary).unwrap();
                demoted.push(active.windows.remove(last));
            }
            if !active.contains(&id) {
                active.windows.insert(0, id);
            }
        } else {
            self.active_group = Some(StageGroup::new(id));
        }

        for win in demoted {
            workspace.floating.park_stage_position_for_cast(&win, false);
            let key = workspace.window_stack_group_key(&win);
            self.insert_into_cast(workspace, win, key);
        }

        if self.parallel_stage_active() {
            for win in self.primary_windows() {
                workspace.floating.clear_stage_manager_default_layout(&win);
            }
            self.clear_auto_use_as_main_timer();
            self.clear_pointer_hover();
        }

        self.enforce_cast_limit(max_cast);
        true
    }

    /// Move a stage window to the cast strip.
    ///
    /// The stage can't be left empty, so if this is the only main window, the most recently used
    /// one from the strip takes its place.
    pub fn on_window_dragged_to_cast(
        &mut self,
        workspace: &mut Workspace<W>,
        id: W::Id,
        max_cast: usize,
    ) -> bool {
        if !self.is_stage_window(&id) || self.has_stage_modal_overlay(workspace) {
            return false;
        }

        if !self.parallel_stage_active() {
            let Some(next) = self.take_next_from_strip() else {
                return false;
            };
            self.set_stage_single(workspace, next, max_cast);
            return true;
        }

        workspace.floating.park_stage_position_for_cast(&id, false);
        if let Some(active) = &mut self.active_group {
            active.remove(&id);
        }
        reset_managed_layout_defaults(workspace, self);

        let key = workspace.window_stack_group_key(&id);
        self.insert_into_cast(workspace, id, key);
        self.enforce_cast_limit(max_cast);
        true
    }

    pub fn is_stage_window(&self, id: &W::Id) -> bool {
        self.active_group.as_ref().is_some_and(|g| g.contains(id))
    }

    pub fn stage_has_main(&self) -> bool {
        self.active_group
            .as_ref()
            .is_some_and(|g| !g.windows.is_empty())
    }

    pub fn is_cast_window(&self, id: &W::Id) -> bool {
        self.cast_groups.iter().any(|g| g.contains(id))
            || self.hidden_groups.iter().any(|g| g.contains(id))
    }

    /// Two or more primary (non-dialog) windows share the main stage.
    pub fn parallel_stage_active(&self) -> bool {
        self.primary_windows().len() >= MAX_PARALLEL_STAGE
    }

    fn group_at_layout_index(&self, idx: usize) -> Option<&StageGroup<W>> {
        if idx < self.cast_groups.len() {
            self.cast_groups.get(idx)
        } else {
            self.hidden_groups.get(idx - self.cast_groups.len())
        }
    }

    /// Number of thumbnails in the strip. Hidden groups don't have one.
    fn total_strip_groups(&self) -> usize {
        self.cast_groups.len()
    }

    pub fn active_windows(&self) -> Vec<W::Id> {
        self.active_group
            .as_ref()
            .map(|g| g.windows.clone())
            .unwrap_or_default()
    }

    pub fn set_hovered_cast(&mut self, hovered: Option<usize>) -> bool {
        if self.hovered_cast == hovered {
            return false;
        }
        self.hovered_cast = hovered;
        true
    }

    fn find_cast_group_by_key(&self, workspace: &Workspace<W>, key: &str) -> Option<usize> {
        self.cast_groups.iter().position(|g| {
            g.windows
                .first()
                .is_some_and(|id| workspace.window_stack_group_key(id) == key)
        })
    }

    /// Replace the stage with a single window; demote everything else to cast.
    fn set_stage_single(&mut self, workspace: &mut Workspace<W>, id: W::Id, max_cast: usize) {
        if self
            .active_group
            .as_ref()
            .is_some_and(|g| g.windows.len() == 1 && g.windows[0] == id)
        {
            return;
        }

        let was_parallel = self.parallel_stage_active();

        Self::remove_from_group_list(&mut self.cast_groups, &id);
        Self::remove_from_group_list(&mut self.hidden_groups, &id);
        if was_parallel {
            reset_managed_layout_defaults(workspace, self);
        }
        self.demote_active_to_cast(workspace, !was_parallel);
        Self::remove_from_group_list(&mut self.cast_groups, &id);
        Self::remove_from_group_list(&mut self.hidden_groups, &id);

        if !was_parallel {
            workspace.floating.restore_stage_saved_position(&id);
        }
        self.active_group = Some(StageGroup::new(id));
        self.enforce_cast_limit(max_cast);
    }

    fn insert_into_cast(&mut self, workspace: &Workspace<W>, id: W::Id, key: String) {
        if !workspace.stage_manager_stack_by_app() {
            Self::remove_from_group_list(&mut self.cast_groups, &id);
            Self::remove_from_group_list(&mut self.hidden_groups, &id);
            self.cast_groups.insert(0, StageGroup::new(id));
            return;
        }

        // The app's group may have been pushed out of the strip.
        if let Some(idx) = self.hidden_groups.iter().position(|g| {
            g.windows
                .first()
                .is_some_and(|id| workspace.window_stack_group_key(id) == key)
        }) {
            let group = self.hidden_groups.remove(idx);
            self.cast_groups.push(group);
        }

        if let Some(idx) = self.find_cast_group_by_key(workspace, &key) {
            let group = &mut self.cast_groups[idx];
            if !group.contains(&id) {
                group.windows.insert(0, id);
            } else {
                group.bring_to_front(&id);
            }
            let group = self.cast_groups.remove(idx);
            self.cast_groups.insert(0, group);
        } else {
            self.cast_groups.insert(0, StageGroup::new(id));
        }
    }

    fn demote_active_to_cast(&mut self, workspace: &mut Workspace<W>, save_pos: bool) {
        if let Some(group) = self.active_group.take() {
            for win in group.windows {
                workspace
                    .floating
                    .park_stage_position_for_cast(&win, save_pos);
                let key = workspace.window_stack_group_key(&win);
                self.insert_into_cast(workspace, win, key);
            }
        }
    }

    fn enforce_cast_limit(&mut self, max_cast: usize) {
        while self.cast_groups.len() > max_cast {
            if let Some(group) = self.cast_groups.pop() {
                self.hidden_groups.insert(0, group);
            }
        }
        // Bring groups back once there is room for them.
        while self.cast_groups.len() < max_cast && !self.hidden_groups.is_empty() {
            self.cast_groups.push(self.hidden_groups.remove(0));
        }
    }

    fn remove_from_group_list(groups: &mut Vec<StageGroup<W>>, id: &W::Id) {
        groups.retain_mut(|g| {
            g.remove(id);
            !g.windows.is_empty()
        });
    }

    fn all_managed_windows(&self) -> Vec<W::Id> {
        let mut ids = Vec::new();
        if let Some(g) = &self.active_group {
            ids.extend(g.windows.iter().cloned());
        }
        for g in &self.cast_groups {
            ids.extend(g.windows.iter().cloned());
        }
        for g in &self.hidden_groups {
            ids.extend(g.windows.iter().cloned());
        }
        ids
    }

    /// Drop stage-manager references to windows that are no longer on this workspace.
    pub fn prune_absent_windows(&mut self, workspace: &Workspace<W>, max_cast: usize) {
        if self
            .interactive_move_stage
            .as_ref()
            .is_some_and(|id| !workspace.has_window(id))
        {
            self.interactive_move_stage = None;
        }

        let on_workspace = |id: &W::Id| workspace.has_window(id);

        self.stage_dialog_parents
            .retain(|(dialog, parent)| on_workspace(dialog) && on_workspace(parent));
        self.new_cast_windows.retain(|w| on_workspace(w));

        if let Some(active) = &mut self.active_group {
            active.windows.retain(|id| on_workspace(id));
            if active.windows.is_empty() {
                self.active_group = None;
            }
        }

        Self::prune_group_list(&mut self.cast_groups, &on_workspace);
        Self::prune_group_list(&mut self.hidden_groups, &on_workspace);

        if self.active_group.is_none() {
            self.active_group = self.take_next_from_strip().map(StageGroup::new);
        }

        self.enforce_cast_limit(max_cast);

        if let Some(hovered) = self.hovered_cast {
            if hovered >= self.total_strip_groups() {
                self.hovered_cast = None;
            }
        }
    }

    fn prune_group_list(groups: &mut Vec<StageGroup<W>>, on_workspace: &impl Fn(&W::Id) -> bool) {
        groups.retain_mut(|g| {
            g.windows.retain(|id| on_workspace(id));
            !g.windows.is_empty()
        });
    }
}

fn build_groups_from_windows<W: LayoutElement>(
    workspace: &Workspace<W>,
    window_ids: &[W::Id],
) -> Vec<StageGroup<W>> {
    let mut groups: HashMap<String, StageGroup<W>> = HashMap::new();
    let mut order: Vec<String> = Vec::new();

    for id in window_ids {
        let key = workspace.window_stack_group_key(id);
        if !groups.contains_key(&key) {
            order.push(key.clone());
            groups.insert(
                key.clone(),
                StageGroup {
                    id: GROUP_ID_COUNTER.next(),
                    windows: Vec::new(),
                },
            );
        }
        groups.get_mut(&key).unwrap().windows.insert(0, id.clone());
    }

    order
        .into_iter()
        .filter_map(|key| groups.remove(&key))
        .collect()
}

/// Apply the stage manager layout to a workspace.
pub fn apply<W: LayoutElement>(
    workspace: &mut Workspace<W>,
    config: &StageManagerConfig,
    state: &mut StageManagerState<W>,
) {
    reorganize(workspace, state);
    for id in state.primary_windows() {
        workspace.floating.remember_stage_natural_size(&id);
    }
    apply_geometry(workspace, config, state);
}

/// Forget manual sizes and positions of the main-stage windows, returning to config defaults.
pub fn reset_main_layout<W: LayoutElement>(
    workspace: &mut Workspace<W>,
    state: &StageManagerState<W>,
) -> bool {
    let ids = state.primary_windows();
    for id in &ids {
        workspace.floating.clear_stage_manager_default_layout(id);
    }
    !ids.is_empty()
}

/// Stack and stage regions derived from config.
#[derive(Debug, Clone, Copy)]
struct StageAreas {
    stack_area: Rectangle<f64, Logical>,
    stage_area: Rectangle<f64, Logical>,
}

/// Position and length of a region along one axis.
///
/// Margins are the real distance to the edges. When `max_len` is smaller than the space left by the
/// margins, the region is centered in that space.
fn place_on_axis(origin: f64, extent: f64, before: f64, after: f64, max_len: f64) -> (f64, f64) {
    let before = before.max(0.).min((extent - 1.).max(0.));
    let after = after.max(0.).min((extent - before - 1.).max(0.));
    let available = (extent - before - after).max(1.);
    let len = max_len.round().clamp(1., available.max(1.));
    (origin + before + (available - len) / 2., len)
}

/// Regions for the stack and the stage. Each region only uses its own margins; the edge they share
/// is controlled exclusively by `stack-main-gap`.
fn compute_areas(
    view_rect: Rectangle<f64, Logical>,
    working_area: Rectangle<f64, Logical>,
    config: &StageManagerConfig,
) -> StageAreas {
    let vertical = config.stack_position.is_vertical();
    let stack_first = matches!(
        config.stack_position,
        StackPosition::Left | StackPosition::Top
    );

    // Along: the axis on which the stack and the stage sit side by side. Across: the other one.
    let (along_loc, along_len, across_loc, across_len) = if vertical {
        (
            working_area.loc.x,
            working_area.size.w,
            working_area.loc.y,
            working_area.size.h,
        )
    } else {
        (
            working_area.loc.y,
            working_area.size.h,
            working_area.loc.x,
            working_area.size.w,
        )
    };
    let (before, after) = match config.stack_position {
        StackPosition::Left => (config.stack_margin_left, config.main_margin_right),
        StackPosition::Right => (config.main_margin_left, config.stack_margin_right),
        StackPosition::Top => (config.stack_margin_top, config.main_margin_bottom),
        StackPosition::Bottom => (config.main_margin_top, config.stack_margin_bottom),
    };
    let (proportion, across_max) = if vertical {
        (
            config.proportion_horizontal,
            config.target_stage_height(view_rect.size.h),
        )
    } else {
        (
            config.proportion_vertical,
            config.target_stage_width(view_rect.size.w),
        )
    };

    let (start, len) = place_on_axis(along_loc, along_len, before, after, f64::INFINITY);
    let gap = config.stack_main_gap.max(0.).min((len - 2.).max(0.));
    let usable = (len - gap).max(2.);
    let stage_len = (usable * proportion).round().clamp(1., usable - 1.);
    let stack_len = usable - stage_len;
    let (stack_start, stage_start) = if stack_first {
        (start, start + stack_len + gap)
    } else {
        (start + stage_len + gap, start)
    };

    let across = |before, after| place_on_axis(across_loc, across_len, before, after, across_max);
    let ((stack_across, stack_across_len), (stage_across, stage_across_len)) = if vertical {
        (
            across(config.stack_margin_top, config.stack_margin_bottom),
            across(config.main_margin_top, config.main_margin_bottom),
        )
    } else {
        (
            across(config.stack_margin_left, config.stack_margin_right),
            across(config.main_margin_left, config.main_margin_right),
        )
    };

    let rect = |along, along_len, across, across_len| {
        if vertical {
            Rectangle::new(
                Point::from((along, across)),
                Size::from((along_len, across_len)),
            )
        } else {
            Rectangle::new(
                Point::from((across, along)),
                Size::from((across_len, along_len)),
            )
        }
    };
    StageAreas {
        stack_area: rect(stack_start, stack_len, stack_across, stack_across_len),
        stage_area: rect(stage_start, stage_len, stage_across, stage_across_len),
    }
}

/// Stage region while the cast strip is hidden.
///
/// With `auto-hide-center-main` the stage keeps its size and moves to the center. Otherwise it also
/// takes the space left by the strip.
fn compute_hidden_stack_stage_area(
    view_rect: Rectangle<f64, Logical>,
    working_area: Rectangle<f64, Logical>,
    config: &StageManagerConfig,
) -> Rectangle<f64, Logical> {
    let mut size = compute_areas(view_rect, working_area, config)
        .stage_area
        .size;
    if !config.auto_hide_center_main {
        if config.stack_position.is_vertical() {
            size.w = f64::INFINITY;
        } else {
            size.h = f64::INFINITY;
        }
    }

    let (x, w) = place_on_axis(
        working_area.loc.x,
        working_area.size.w,
        config.main_margin_left,
        config.main_margin_right,
        size.w,
    );
    let (y, h) = place_on_axis(
        working_area.loc.y,
        working_area.size.h,
        config.main_margin_top,
        config.main_margin_bottom,
        size.h,
    );
    Rectangle::new(Point::from((x, y)), Size::from((w, h)))
}

fn cast_stack_window_ids<W: LayoutElement>(state: &StageManagerState<W>) -> Vec<W::Id> {
    state
        .cast_groups
        .iter()
        .filter_map(|group| group.windows.first().cloned())
        .collect()
}

fn focus_cast_stack_neighbor<W: LayoutElement>(
    state: &StageManagerState<W>,
    config: &StageManagerConfig,
    current: &W::Id,
    direction: FocusDirection,
) -> Option<W::Id> {
    let target_id = state
        .cast_group_front_for(current)
        .unwrap_or_else(|| current.clone());
    let windows = cast_stack_window_ids(state);
    let idx = windows.iter().position(|id| id == &target_id)?;

    let delta = match (config.stack_position, direction) {
        (StackPosition::Left | StackPosition::Right, FocusDirection::Up) => -1,
        (StackPosition::Left | StackPosition::Right, FocusDirection::Down) => 1,
        (StackPosition::Top | StackPosition::Bottom, FocusDirection::Left) => -1,
        (StackPosition::Top | StackPosition::Bottom, FocusDirection::Right) => 1,
        _ => return None,
    };

    let new_idx = idx.checked_add_signed(delta)?;
    windows.get(new_idx).cloned()
}

/// Try stage-manager-specific focus moves that keep stack navigation off the main stage.
pub fn try_focus_neighbor<W: LayoutElement>(
    workspace: &Workspace<W>,
    state: &StageManagerState<W>,
    config: &StageManagerConfig,
    direction: FocusDirection,
) -> Option<W::Id> {
    let active = workspace.active_window()?.id();

    if state.is_cast_window(active) {
        return focus_cast_stack_neighbor(state, config, active, direction);
    }

    if state.is_stage_window(active) {
        // A parallel main stage is one focus group. Always try the other main window before
        // crossing the stage boundary into the cast strip, even when moving toward that edge.
        let allowed = state.active_windows();
        let distance = match direction {
            FocusDirection::Up => {
                |focus: Point<f64, Logical>, other: Point<f64, Logical>| focus.y - other.y
            }
            FocusDirection::Down => {
                |focus: Point<f64, Logical>, other: Point<f64, Logical>| other.y - focus.y
            }
            FocusDirection::Left => {
                |focus: Point<f64, Logical>, other: Point<f64, Logical>| focus.x - other.x
            }
            FocusDirection::Right => {
                |focus: Point<f64, Logical>, other: Point<f64, Logical>| other.x - focus.x
            }
        };
        if let Some(neighbor) = workspace
            .floating
            .find_directional_among(active, &allowed, distance)
        {
            return Some(neighbor);
        }

        let toward_stack = matches!(
            (config.stack_position, direction),
            (StackPosition::Left, FocusDirection::Left)
                | (StackPosition::Right, FocusDirection::Right)
                | (StackPosition::Top, FocusDirection::Up)
                | (StackPosition::Bottom, FocusDirection::Down)
        );
        if toward_stack {
            return cast_stack_window_ids(state).into_iter().next();
        }
    }

    None
}

fn pointer_in_edge_reveal_zone(
    point: Point<f64, Logical>,
    view_rect: Rectangle<f64, Logical>,
    working_area: Rectangle<f64, Logical>,
    config: &StageManagerConfig,
) -> bool {
    if !view_rect.contains(point) {
        return false;
    }

    let left = view_rect.loc.x;
    let top = view_rect.loc.y;
    let right = left + view_rect.size.w;
    let bottom = top + view_rect.size.h;
    let width = config.auto_hide_edge_width;

    // Anchor the reveal zone to the physical output edge selected by stack-position. Keep its
    // orthogonal span inside the working area so panels on other edges do not create surprising
    // hot zones. An exclusive zone on the selected edge must not make the stack unreachable.
    match config.stack_position {
        StackPosition::Left => {
            point.x < left + width
                && point.y >= working_area.loc.y
                && point.y < working_area.loc.y + working_area.size.h
        }
        StackPosition::Right => {
            point.x >= right - width
                && point.y >= working_area.loc.y
                && point.y < working_area.loc.y + working_area.size.h
        }
        StackPosition::Top => {
            point.y < top + width
                && point.x >= working_area.loc.x
                && point.x < working_area.loc.x + working_area.size.w
        }
        StackPosition::Bottom => {
            point.y >= bottom - width
                && point.x >= working_area.loc.x
                && point.x < working_area.loc.x + working_area.size.w
        }
    }
}

pub fn pointer_in_stack_area(
    point: Point<f64, Logical>,
    view_rect: Rectangle<f64, Logical>,
    working_area: Rectangle<f64, Logical>,
    config: &StageManagerConfig,
) -> bool {
    compute_areas(view_rect, working_area, config)
        .stack_area
        .contains(point)
}

pub fn pointer_in_stage_area(
    point: Point<f64, Logical>,
    view_rect: Rectangle<f64, Logical>,
    working_area: Rectangle<f64, Logical>,
    config: &StageManagerConfig,
) -> bool {
    compute_areas(view_rect, working_area, config)
        .stage_area
        .contains(point)
}

/// Place a window dropped from another monitor onto the main stage and reset its layout.
pub fn cross_monitor_move_finish<W: LayoutElement>(
    workspace: &mut Workspace<W>,
    config: &StageManagerConfig,
    state: &mut StageManagerState<W>,
    window: &W::Id,
) -> bool {
    state.set_stage_single(workspace, window.clone(), config.max_cast_groups);
    if config.auto_hide_stack {
        state.hide_stack();
    }
    reset_main_layout(workspace, state);

    reorganize(workspace, state);
    apply_geometry(workspace, config, state);
    true
}

pub fn strip_drag_end<W: LayoutElement>(
    workspace: &mut Workspace<W>,
    config: &StageManagerConfig,
    state: &mut StageManagerState<W>,
    window: &W::Id,
    pointer: Point<f64, Logical>,
) -> bool {
    let working_area = workspace.working_area();
    let view_rect = workspace.view_rect();

    let changed = if pointer_in_stage_area(pointer, view_rect, working_area, config) {
        state.on_window_dragged_to_stage(workspace, window.clone(), config.max_cast_groups)
    } else if pointer_in_stack_area(pointer, view_rect, working_area, config)
        && state.is_stage_window(window)
    {
        state.on_window_dragged_to_cast(workspace, window.clone(), config.max_cast_groups)
    } else {
        false
    };

    if let Some(tile) = workspace.tiles_mut().find(|t| t.window().id() == window) {
        tile.interactive_move_offset = Point::from((0., 0.));
    }

    if changed {
        if config.auto_hide_stack && state.is_stage_window(window) {
            state.hide_stack();
        }
        reorganize(workspace, state);
    }
    apply_geometry(workspace, config, state);
    changed
}

pub fn scroll_cast<W: LayoutElement>(
    workspace: &mut Workspace<W>,
    config: &StageManagerConfig,
    state: &mut StageManagerState<W>,
    delta_y: f64,
) -> bool {
    if delta_y == 0. || workspace.is_active_pending_fullscreen() {
        return false;
    }

    let working_area = workspace.working_area();
    let areas = compute_areas(workspace.view_rect(), working_area, config);
    let slot_gap = workspace.options.layout.gaps;
    let content_extent = cast_content_extent(
        &state.cast_group_layouts,
        slot_gap,
        config.stack_position.is_vertical(),
    );
    let viewport_extent = if config.stack_position.is_vertical() {
        areas.stack_area.size.h
    } else {
        areas.stack_area.size.w
    };
    let max_scroll = (content_extent - viewport_extent).max(0.);

    let delta = delta_y * STACK_SCROLL_MOUSE_FACTOR;
    let old = state.cast_scroll_offset;
    // Don't snap back to the focused thumbnail until the focus changes.
    state.scrolled_away_from = workspace.active_window().map(|w| w.id().clone());
    state.cast_scroll_offset = (state.cast_scroll_offset + delta).clamp(0., max_scroll);

    if (state.cast_scroll_offset - old).abs() < f64::EPSILON {
        return false;
    }

    reorganize(workspace, state);
    apply_geometry(workspace, config, state);
    true
}

pub fn pointer_motion<W: LayoutElement>(
    workspace: &mut Workspace<W>,
    config: &StageManagerConfig,
    state: &mut StageManagerState<W>,
    point: Point<f64, Logical>,
) -> bool {
    if state.parallel_stage_active() && !config.auto_hide_stack {
        return false;
    }

    // Hovering the cast strip must not reorganize layout while the main stage window is
    // fullscreen — reorganize() would pull it out of the scrolling layout.
    if workspace.is_active_pending_fullscreen() {
        return false;
    }

    let working_area = workspace.working_area();
    let mut auto_hide_changed = false;

    if config.auto_hide_stack {
        let now = workspace.clock.now_unadjusted();
        if !state.stack_revealed {
            let at_edge =
                pointer_in_edge_reveal_zone(point, workspace.view_rect(), working_area, config);
            let changed = if at_edge {
                if state.stack_reveal_since.is_none() {
                    state.stack_reveal_since = Some(now);
                    true
                } else {
                    false
                }
            } else {
                state.stack_reveal_since.take().is_some()
            };
            state.stack_dismiss_since = None;
            return changed;
        }

        state.stack_reveal_since = None;
        if pointer_in_stack_area(point, workspace.view_rect(), working_area, config) {
            auto_hide_changed = state.stack_dismiss_since.take().is_some();
        } else if state.stack_dismiss_since.is_none() {
            state.stack_dismiss_since = Some(now);
            auto_hide_changed = true;
        }
    }

    let hovered = if pointer_in_stack_area(point, workspace.view_rect(), working_area, config) {
        hit_test_cast_groups(point, &state.cast_group_layouts)
    } else {
        None
    };

    let hover_changed = state.set_hovered_cast(hovered);
    if hover_changed {
        reorganize(workspace, state);
        apply_geometry(workspace, config, state);
    }
    hover_changed || auto_hide_changed
}

/// Advance edge-reveal and dismiss timers for an auto-hidden cast strip.
pub fn tick_auto_hide<W: LayoutElement>(
    workspace: &Workspace<W>,
    config: &StageManagerConfig,
    state: &mut StageManagerState<W>,
) -> bool {
    if !config.auto_hide_stack {
        state.stack_reveal_since = None;
        state.stack_dismiss_since = None;
        return false;
    }

    if state.has_stage_modal_overlay(workspace) {
        return state.hide_stack();
    }

    let now = workspace.clock.now_unadjusted();
    if let Some(since) = state.stack_reveal_since {
        let delay = Duration::from_millis(config.auto_hide_reveal_delay_ms.into());
        if now.saturating_sub(since) >= delay {
            return state.reveal_stack();
        }
    }

    if let Some(since) = state.stack_dismiss_since {
        let delay = Duration::from_millis(config.auto_hide_dismiss_delay_ms.into());
        if now.saturating_sub(since) >= delay {
            return state.hide_stack();
        }
    }

    false
}

/// Promote a focused cast slot to main after the dwell delay.
pub fn tick_auto_use_as_main<W: LayoutElement>(
    workspace: &mut Workspace<W>,
    config: &StageManagerConfig,
    state: &mut StageManagerState<W>,
    suppress: bool,
) -> bool {
    if !config.auto_use_as_main || suppress {
        let had_state = state.interaction_target.is_some() || state.interaction_since.is_some();
        state.interaction_target = None;
        state.interaction_since = None;
        return had_state;
    }

    if workspace.is_active_pending_fullscreen() {
        let had_state = state.interaction_target.is_some() || state.interaction_since.is_some();
        state.clear_auto_use_as_main_timer();
        return had_state;
    }

    if state.has_stage_modal_overlay(workspace) {
        let had_state = state.interaction_target.is_some() || state.interaction_since.is_some();
        state.interaction_target = None;
        state.interaction_since = None;
        return had_state;
    }

    if state.parallel_stage_active() {
        let had_state = state.interaction_target.is_some() || state.interaction_since.is_some();
        state.clear_auto_use_as_main_timer();
        return had_state;
    }

    let focused_cast = workspace
        .active_window()
        .and_then(|w| state.cast_index_for(w.id()));

    let target = focused_cast;
    let now = workspace.clock.now_unadjusted();
    let mut changed = false;

    if target != state.interaction_target {
        if let Some(idx) = target {
            if let Some(id) = state
                .group_at_layout_index(idx)
                .and_then(|g| g.windows.first().cloned())
            {
                state.consume_promote_defer(&id);
            }
        }
        state.interaction_target = target;
        state.interaction_since = target.map(|_| now);
        changed = true;
    }

    let Some(idx) = target else {
        return changed;
    };
    let Some(since) = state.interaction_since else {
        return changed;
    };

    let delay = Duration::from_millis(u64::from(config.auto_use_as_main_delay_ms));
    if now.saturating_sub(since) < delay {
        return changed;
    }

    let Some(id) = state
        .group_at_layout_index(idx)
        .and_then(|g| g.windows.first())
        .cloned()
    else {
        return changed;
    };

    if state.is_stage_window(&id) {
        state.interaction_target = None;
        state.interaction_since = None;
        return changed;
    }

    state.consume_promote_defer(&id);
    state.set_stage_single(workspace, id, config.max_cast_groups);
    state.interaction_target = None;
    state.interaction_since = None;
    true
}

pub fn disable<W: LayoutElement>(workspace: &mut Workspace<W>) {
    let floating_ids: Vec<W::Id> = workspace
        .floating
        .tiles()
        .map(|t| t.window().id().clone())
        .collect();

    for id in &floating_ids {
        if workspace.floating.has_window(id) {
            workspace.floating.clear_stage_manager_thumb(id);
        }
    }

    for id in floating_ids {
        if workspace.floating.has_window(&id) {
            let removed = workspace.floating.remove_tile(&id);
            workspace.scrolling.add_tile(
                None,
                removed.tile,
                false,
                removed.width,
                removed.is_full_width,
                None,
            );
        }
    }

    workspace.set_floating_inactive();
    workspace.scrolling.set_view_offset_for_stage_manager(0.);
}

fn cast_content_extent(layouts: &[CastGroupLayout], slot_gap: f64, vertical: bool) -> f64 {
    if layouts.is_empty() {
        return 0.;
    }
    let total: f64 = layouts
        .iter()
        .map(|l| {
            if vertical {
                l.rect.size.h + slot_gap
            } else {
                l.rect.size.w + slot_gap
            }
        })
        .sum();
    total - slot_gap
}

fn hit_test_cast_groups(point: Point<f64, Logical>, layouts: &[CastGroupLayout]) -> Option<usize> {
    layouts.iter().enumerate().rev().find_map(|(idx, layout)| {
        let mut rect = layout.rect;
        rect.loc -= Point::from((CAST_HIT_PADDING, CAST_HIT_PADDING));
        rect.size += Size::from((CAST_HIT_PADDING * 2., CAST_HIT_PADDING * 2.));
        rect.contains(point).then_some(idx)
    })
}

fn reset_managed_layout_defaults<W: LayoutElement>(
    workspace: &mut Workspace<W>,
    state: &StageManagerState<W>,
) {
    for id in state.all_managed_windows() {
        workspace.floating.clear_stage_manager_default_layout(&id);
    }
}

fn reorganize<W: LayoutElement>(workspace: &mut Workspace<W>, state: &StageManagerState<W>) {
    for id in state.all_managed_windows() {
        move_to_floating(workspace, &id);
    }
}

fn move_to_floating<W: LayoutElement>(workspace: &mut Workspace<W>, id: &W::Id) {
    if workspace.is_active_pending_fullscreen()
        && workspace
            .scrolling
            .active_window()
            .is_some_and(|w| w.id() == id)
    {
        return;
    }

    if !workspace.floating.has_window(id) && workspace.scrolling.contains_window(id) {
        let mut removed = workspace.scrolling.remove_tile(id, Transaction::new());
        removed.tile.stop_move_animations();
        workspace.floating.add_tile(removed.tile, false);
    }
}

/// Largest scroll offset of a strip with `count` thumbnails.
fn max_cast_scroll(
    count: usize,
    thumb_extent: f64,
    slot_gap: f64,
    areas: StageAreas,
    vertical: bool,
) -> f64 {
    let content = (count as f64 * (thumb_extent + slot_gap) - slot_gap).max(0.);
    let viewport = if vertical {
        areas.stack_area.size.h
    } else {
        areas.stack_area.size.w
    };
    (content - viewport).max(0.)
}

/// Scroll the cast stack so the focused cast thumbnail stays visible.
fn scroll_stack_to_focused_cast<W: LayoutElement>(
    workspace: &Workspace<W>,
    config: &StageManagerConfig,
    state: &mut StageManagerState<W>,
    areas: StageAreas,
    thumb_width: i32,
    thumb_height: i32,
) {
    let Some(window) = workspace.active_window() else {
        return;
    };
    if state.scrolled_away_from.as_ref() == Some(window.id()) {
        return;
    }
    state.scrolled_away_from = None;
    let Some(index) = state
        .cast_index_for(window.id())
        .filter(|idx| *idx < state.cast_groups.len())
    else {
        return;
    };

    let slot_gap = workspace.options.layout.gaps;
    let vertical = config.stack_position.is_vertical();
    let thumb_extent = if vertical {
        f64::from(thumb_height)
    } else {
        f64::from(thumb_width)
    };

    let n = state.total_strip_groups();
    if n == 0 {
        return;
    }

    let max_scroll = max_cast_scroll(n, thumb_extent, slot_gap, areas, vertical);
    let viewport_extent = if vertical {
        areas.stack_area.size.h
    } else {
        areas.stack_area.size.w
    };

    let item_start = index as f64 * (thumb_extent + slot_gap);
    let item_end = item_start + thumb_extent;

    let mut scroll = state.cast_scroll_offset;
    if item_start < scroll {
        scroll = item_start;
    } else if item_end > scroll + viewport_extent {
        scroll = (item_end - viewport_extent).min(max_scroll);
    }

    state.cast_scroll_offset = scroll;
}

fn cast_thumb_size(
    view_rect: Rectangle<f64, Logical>,
    areas: StageAreas,
    config: &StageManagerConfig,
) -> (i32, i32) {
    if config.stack_position.is_vertical() {
        let thumb_width = areas.stack_area.size.w.round().max(1.) as i32;
        let thumb_height = (view_rect.size.h * config.thumb_scale).round().max(1.) as i32;
        (thumb_width, thumb_height)
    } else {
        let thumb_width = (view_rect.size.w * config.thumb_scale).round().max(1.) as i32;
        let thumb_height = areas.stack_area.size.h.round().max(1.) as i32;
        (thumb_width, thumb_height)
    }
}

fn apply_geometry<W: LayoutElement>(
    workspace: &mut Workspace<W>,
    config: &StageManagerConfig,
    state: &mut StageManagerState<W>,
) {
    state.prune_absent_windows(workspace, config.max_cast_groups);

    let working_area = workspace.working_area();
    let view_rect = workspace.view_rect();
    let stack_visible = state.stack_visible(config);
    let stage_area = if stack_visible {
        let areas = compute_areas(view_rect, working_area, config);
        let (thumb_width, thumb_height) = cast_thumb_size(view_rect, areas, config);
        scroll_stack_to_focused_cast(workspace, config, state, areas, thumb_width, thumb_height);
        state.cast_group_layouts =
            apply_cast_strip(workspace, config, areas, thumb_width, thumb_height, state);
        areas.stage_area
    } else {
        hide_cast_strip(workspace, state);
        compute_hidden_stack_stage_area(view_rect, working_area, config)
    };

    apply_stage_geometry(workspace, stage_area, state);

    if let Some(active) = workspace.active_window().map(|w| w.id().clone()) {
        if state.is_cast_window(&active) {
            workspace.floating.raise_to_top(&active);
        } else if state.is_stage_window(&active) {
            raise_stage_group_z_order(workspace, state, Some(&active));
        }
    } else if let Some(hovered) = state.hovered_cast {
        if let Some(id) = state
            .group_at_layout_index(hovered)
            .and_then(|g| g.windows.first())
        {
            workspace.floating.raise_to_top(id);
        }
    }

    workspace.scrolling.set_view_offset_for_stage_manager(0.);
}

fn hide_cast_strip<W: LayoutElement>(
    workspace: &mut Workspace<W>,
    state: &mut StageManagerState<W>,
) {
    state.cast_group_layouts.clear();
    for group in state.cast_groups.iter().chain(state.hidden_groups.iter()) {
        for id in &group.windows {
            move_to_floating(workspace, id);
            workspace.floating.set_stage_manager_strip_inert(id);
        }
    }
}

fn apply_cast_strip<W: LayoutElement>(
    workspace: &mut Workspace<W>,
    config: &StageManagerConfig,
    areas: StageAreas,
    thumb_width: i32,
    thumb_height: i32,
    state: &mut StageManagerState<W>,
) -> Vec<CastGroupLayout> {
    let thumb = Size::from((f64::from(thumb_width), f64::from(thumb_height)));
    let slot_gap = workspace.options.layout.gaps;
    let vertical = config.stack_position.is_vertical();
    let step = if vertical { thumb.h } else { thumb.w } + slot_gap;

    let max_scroll = max_cast_scroll(
        state.cast_groups.len(),
        step - slot_gap,
        slot_gap,
        areas,
        vertical,
    );
    state.cast_scroll_offset = state.cast_scroll_offset.clamp(0., max_scroll);

    let mut layouts = Vec::new();
    for (idx, group) in state.cast_groups.iter().enumerate() {
        let offset = idx as f64 * step - state.cast_scroll_offset;
        let mut pos = areas.stack_area.loc;
        if vertical {
            pos.y += offset;
        } else {
            pos.x += offset;
        }
        let rect = Rectangle::new(pos, thumb);
        layouts.push(CastGroupLayout { rect });
        layout_cast_group_slot(workspace, rect, areas.stack_area, group);
    }

    // Groups over max-cast-groups stay out of the strip until there is room.
    for id in state.hidden_groups.iter().flat_map(|group| &group.windows) {
        move_to_floating(workspace, id);
        workspace.floating.set_stage_manager_strip_inert(id);
    }

    layouts
}

/// Lay out one cast slot: front window visible, siblings stacked inert.
fn layout_cast_group_slot<W: LayoutElement>(
    workspace: &mut Workspace<W>,
    rect: Rectangle<f64, Logical>,
    stack_area: Rectangle<f64, Logical>,
    group: &StageGroup<W>,
) {
    for id in &group.windows {
        move_to_floating(workspace, id);
    }
    let Some((front, siblings)) = group.windows.split_first() else {
        return;
    };
    for id in siblings {
        workspace.floating.set_stage_manager_strip_inert(id);
    }

    match rect.intersection(stack_area) {
        Some(visible) if visible.size.w > 0. && visible.size.h > 0. => {
            // Crop thumbnails scrolled partially out of the strip.
            let clip =
                (visible != rect).then(|| Rectangle::new(visible.loc - rect.loc, visible.size));
            workspace
                .floating
                .set_stage_manager_strip_geometry(front, rect, clip);
            workspace.floating.raise_to_top(front);
        }
        _ => workspace.floating.set_stage_manager_strip_inert(front),
    }
}

fn is_stage_child_overlay<W: LayoutElement>(
    _workspace: &Workspace<W>,
    state: &StageManagerState<W>,
    id: &W::Id,
) -> bool {
    state.is_stage_dialog(id)
}

fn raise_stage_group_z_order<W: LayoutElement>(
    workspace: &mut Workspace<W>,
    state: &StageManagerState<W>,
    active: Option<&W::Id>,
) {
    let Some(group) = &state.active_group else {
        return;
    };

    for id in &group.windows {
        if !is_stage_child_overlay(workspace, state, id) {
            workspace.floating.raise_with_descendants_to_top(id);
        }
    }

    if let Some(active) = active {
        let top = state
            .stage_modal_overlay_for_parent(workspace, active)
            .unwrap_or_else(|| active.clone());
        workspace.floating.raise_with_descendants_to_top(&top);
    }
}

fn apply_stage_geometry<W: LayoutElement>(
    workspace: &mut Workspace<W>,
    stage_area: Rectangle<f64, Logical>,
    state: &StageManagerState<W>,
) {
    let Some(group) = &state.active_group else {
        return;
    };

    for id in &group.windows {
        move_to_floating(workspace, id);
    }

    let primary_windows = state.primary_windows();
    let n = primary_windows.len();
    if n == 0 {
        return;
    }

    let gap = workspace.options.layout.gaps;
    let slot_width = ((stage_area.size.w - gap * (n - 1) as f64) / n as f64)
        .floor()
        .max(1.);

    for (i, id) in primary_windows.iter().enumerate() {
        if !workspace.floating.has_window(id) {
            continue;
        }

        let mut slot = stage_area;
        // Parallel windows always split the stage evenly. A single window keeps the size and
        // position that the user gave it, limited to the stage.
        let (saved_size, saved_pos) = if n > 1 {
            slot.loc.x += i as f64 * (slot_width + gap);
            slot.size.w = slot_width;
            (None, None)
        } else {
            (
                workspace.floating.stage_manager_saved_size(id),
                workspace.floating.stage_manager_saved_pos(id),
            )
        };

        // Sizes requested from the window don't include the border.
        let available = workspace.floating.window_size_for_tile_size(id, slot.size);
        let size = resolve_stage_window_size(saved_size, available.w, available.h);
        let tile_size = workspace.floating.set_stage_window_size(id, size);

        let pos = saved_pos
            .map(|pos| workspace.floating.scale_by_working_area(pos))
            .unwrap_or_else(|| {
                slot.loc + (slot.size.to_point() - tile_size.to_point()).downscale(2.)
            });
        let pos = clamp_window_to_area(pos, tile_size, slot);
        workspace.floating.set_tile_position(id, pos);
    }

    // Parent geometry must be final before positioning overlays. The vector is insertion-ordered,
    // so nested dialogs are centered after their own parent dialog.
    center_dialog_overlays(workspace, state);
}

fn clamp_window_to_area(
    pos: Point<f64, Logical>,
    size: Size<f64, Logical>,
    area: Rectangle<f64, Logical>,
) -> Point<f64, Logical> {
    let max_x = area.loc.x + (area.size.w - size.w).max(0.);
    let max_y = area.loc.y + (area.size.h - size.h).max(0.);
    Point::from((
        pos.x.clamp(area.loc.x, max_x),
        pos.y.clamp(area.loc.y, max_y),
    ))
}

pub(super) fn center_dialog_overlays<W: LayoutElement>(
    workspace: &mut Workspace<W>,
    state: &StageManagerState<W>,
) {
    for (dialog, parent) in &state.stage_dialog_parents {
        workspace
            .floating
            .center_stage_dialog_on_parent(dialog, parent);
    }
}

fn resolve_stage_window_size(
    saved: Option<Size<i32, Logical>>,
    available_width: f64,
    available_height: f64,
) -> Size<i32, Logical> {
    let default_w = available_width.round().max(1.) as i32;
    let default_h = available_height.round().max(1.) as i32;

    let mut size = saved.unwrap_or_else(|| Size::from((default_w, default_h)));

    size.w = (size.w as f64).min(available_width).round().max(1.) as i32;
    size.h = (size.h as f64).min(available_height).round().max(1.) as i32;

    size
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vertical_regions_share_one_frame_and_exact_gap() {
        let view_rect = Rectangle::new(Point::from((0., 0.)), Size::from((1920., 1080.)));
        let working_area = Rectangle::new(Point::from((0., 36.)), Size::from((1920., 1043.)));
        let config = StageManagerConfig {
            stack_position: StackPosition::Left,
            proportion_horizontal: 0.85,
            proportion_vertical: 0.8,
            ..Default::default()
        };

        let areas = compute_areas(view_rect, working_area, &config);
        let outer_width = working_area.size.w - 8.;
        let usable_width = outer_width - 2.;
        let expected_height = view_rect.size.h * 0.8;
        let expected_y =
            working_area.loc.y + 4. + (working_area.size.h - 8. - expected_height) / 2.;

        assert_eq!(areas.stack_area.loc.y, expected_y);
        assert_eq!(areas.stage_area.loc.y, expected_y);
        assert_eq!(areas.stack_area.size.h, expected_height);
        assert_eq!(areas.stage_area.size.h, expected_height);
        assert_eq!(areas.stage_area.size.w, (usable_width * 0.85).round());
        assert_eq!(
            areas.stage_area.loc.x - (areas.stack_area.loc.x + areas.stack_area.size.w),
            2.
        );
    }

    #[test]
    fn vertical_stack_alignment_is_symmetric_on_the_right() {
        let view_rect = Rectangle::new(Point::from((10., 0.)), Size::from((1600., 1000.)));
        let working_area = Rectangle::new(Point::from((10., 20.)), Size::from((1600., 900.)));
        let config = StageManagerConfig {
            stack_position: StackPosition::Right,
            proportion_vertical: 0.7,
            ..Default::default()
        };

        let areas = compute_areas(view_rect, working_area, &config);
        let expected_height = config.target_stage_height(view_rect.size.h);
        let expected_y =
            working_area.loc.y + 4. + (working_area.size.h - 8. - expected_height) / 2.;

        assert!((areas.stage_area.loc.y - expected_y).abs() < f64::EPSILON);
        assert!((areas.stage_area.size.h - expected_height).abs() < f64::EPSILON);
        assert_eq!(areas.stack_area.loc.y, areas.stage_area.loc.y);
        assert_eq!(areas.stack_area.size.h, areas.stage_area.size.h);
        assert_eq!(areas.stack_area.loc.x + areas.stack_area.size.w, 1606.);
        assert_eq!(
            areas.stack_area.loc.x - (areas.stage_area.loc.x + areas.stage_area.size.w),
            2.
        );
    }

    #[test]
    fn stage_manager_uses_margins_only_at_outer_edges() {
        let view_rect = Rectangle::from_size(Size::from((1000., 800.)));
        let working_area = view_rect;
        let config = StageManagerConfig {
            stack_position: StackPosition::Left,
            proportion_horizontal: 0.8,
            proportion_vertical: 1.,
            stack_main_gap: 10.,
            stack_margin_left: 3.,
            stack_margin_right: 5.,
            stack_margin_top: 7.,
            stack_margin_bottom: 11.,
            main_margin_left: 13.,
            main_margin_right: 17.,
            main_margin_top: 19.,
            main_margin_bottom: 23.,
            ..Default::default()
        };

        let areas = compute_areas(view_rect, working_area, &config);
        assert_eq!(
            areas.stack_area,
            Rectangle::new(Point::from((3., 7.)), Size::from((194., 782.)))
        );
        assert_eq!(
            areas.stage_area,
            Rectangle::new(Point::from((207., 19.)), Size::from((776., 758.)))
        );
        assert_eq!(
            areas.stage_area.loc.x - (areas.stack_area.loc.x + areas.stack_area.size.w),
            10.
        );
    }

    #[test]
    fn stack_and_stage_margins_are_independent_on_every_side() {
        let view_rect = Rectangle::from_size(Size::from((1000., 800.)));
        let end =
            |r: Rectangle<f64, Logical>| (1000. - r.loc.x - r.size.w, 800. - r.loc.y - r.size.h);
        for pos in [
            StackPosition::Left,
            StackPosition::Right,
            StackPosition::Top,
            StackPosition::Bottom,
        ] {
            let config = StageManagerConfig {
                stack_position: pos,
                proportion_horizontal: if pos.is_vertical() { 0.7 } else { 1. },
                proportion_vertical: if pos.is_vertical() { 1. } else { 0.7 },
                stack_main_gap: 6.,
                stack_margin_left: 1.,
                stack_margin_right: 2.,
                stack_margin_top: 3.,
                stack_margin_bottom: 4.,
                main_margin_left: 10.,
                main_margin_right: 20.,
                main_margin_top: 30.,
                main_margin_bottom: 40.,
                ..Default::default()
            };
            let StageAreas {
                stack_area: stack,
                stage_area: stage,
            } = compute_areas(view_rect, view_rect, &config);

            if pos != StackPosition::Right {
                assert_eq!(stack.loc.x, 1., "{pos:?}");
            }
            if pos != StackPosition::Left {
                assert_eq!(end(stack).0, 2., "{pos:?}");
                assert_eq!(stage.loc.x, 10., "{pos:?}");
            }
            if pos != StackPosition::Bottom {
                assert_eq!(stack.loc.y, 3., "{pos:?}");
            }
            if pos != StackPosition::Top {
                assert_eq!(end(stack).1, 4., "{pos:?}");
                assert_eq!(stage.loc.y, 30., "{pos:?}");
            }
            if pos != StackPosition::Right {
                assert_eq!(end(stage).0, 20., "{pos:?}");
            }
            if pos != StackPosition::Bottom {
                assert_eq!(end(stage).1, 40., "{pos:?}");
            }

            let gap = match pos {
                StackPosition::Left => stage.loc.x - stack.loc.x - stack.size.w,
                StackPosition::Right => stack.loc.x - stage.loc.x - stage.size.w,
                StackPosition::Top => stage.loc.y - stack.loc.y - stack.size.h,
                StackPosition::Bottom => stack.loc.y - stage.loc.y - stage.size.h,
            };
            assert_eq!(gap, 6., "{pos:?}");
        }
    }

    #[test]
    fn resolve_stage_window_size_keeps_saved_width() {
        let saved = Size::from((1200, 800));
        let size = resolve_stage_window_size(Some(saved), 1800., 1080.);
        assert_eq!(size.w, 1200);
    }

    #[test]
    fn resolve_stage_window_size_defaults_to_available_size() {
        let size = resolve_stage_window_size(None, 1800., 900.);
        assert_eq!(size.w, 1800);
        assert_eq!(size.h, 900);
    }

    #[test]
    fn resolve_stage_window_size_clamps_saved_height() {
        let saved = Size::from((1200, 2000));
        let size = resolve_stage_window_size(Some(saved), 1800., 900.);
        assert_eq!(size.w, 1200);
        assert_eq!(size.h, 900);
    }

    #[test]
    fn app_geometry_is_clamped_inside_main_region() {
        let area = Rectangle::new(Point::from((100., 50.)), Size::from((800., 600.)));
        let size = Size::from((300., 200.));
        assert_eq!(
            clamp_window_to_area(Point::from((-50., 700.)), size, area),
            Point::from((100., 450.))
        );
    }
}

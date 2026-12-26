//! Labels on everything that looks clickable, to click it from the keyboard.
//!
//! Opening the labels takes a picture of the output and looks for targets in it, see [`detect`].
//! This finds things in any application, but it's guesswork: some targets can be missing.

use std::cell::RefCell;
use std::f64::consts::{FRAC_PI_2, PI};
use std::sync::Arc;
use std::thread;

use anyhow::Context as _;
use niri_config::{Color, CornerRadius};
use pangocairo::cairo::{self, ImageSurface};
use pangocairo::pango::{AttrInt, AttrList, FontDescription};
use smithay::backend::renderer::element::Kind;
use smithay::backend::renderer::gles::{GlesRenderer, GlesTexture};
use smithay::input::keyboard::Keysym;
use smithay::output::Output;
use smithay::reexports::calloop;
use smithay::reexports::gbm::Format as Fourcc;
use smithay::utils::{Logical, Point, Rectangle, Scale, Size, Transform};

use self::detect::Area;
use crate::niri::{Niri, PointerVisibility, State};
use crate::niri_render_elements;
use crate::render_helpers::background_effect::{
    BackgroundEffect, BackgroundEffectElement, RenderParams,
};
use crate::render_helpers::memory::MemoryBuffer;
use crate::render_helpers::primary_gpu_texture::PrimaryGpuTextureRenderElement;
use crate::render_helpers::solid_color::{SolidColorBuffer, SolidColorRenderElement};
use crate::render_helpers::texture::{TextureBuffer, TextureRenderElement};
use crate::render_helpers::xray::XrayPos;
use crate::render_helpers::{render_to_vec, RenderCtx, RenderTarget};
use crate::utils::output_size;
use crate::utils::region::TransformedRegion;

mod detect;

const BTN_LEFT: u32 = 0x110;
const BTN_RIGHT: u32 = 0x111;

const FONT: &str = "JetBrains Mono, monospace bold 13px";
const TAG_HEIGHT: i32 = 22;
const TAG_PADDING: i32 = 7;
const CHAR_WIDTH: i32 = 9;
const TAG_RADIUS: i32 = 7;
/// Darkens the screen a little so that labels stand out.
const DIM_COLOR: [f32; 4] = [0., 0., 0., 0.2];
/// Opacity of the part of a label that is already typed.
const TYPED_ALPHA: f32 = 0.45;

/// Targets closer than this to each other are the same thing.
const MIN_DISTANCE: f64 = 8.;

niri_render_elements! {
    PointerHintsRenderElement => {
        Texture = PrimaryGpuTextureRenderElement,
        BackgroundEffect = BackgroundEffectElement,
        SolidColor = SolidColorRenderElement,
    }
}

pub struct PointerHints {
    state: HintsState,
    /// Blur behind the labels, the same one that is used behind windows and panels.
    blur: BackgroundEffect,
    /// Identifies the last search, to ignore results of the earlier ones.
    search: u64,
}

enum HintsState {
    Closed,
    /// Looking for targets on this output.
    Searching(Output),
    Open(Hints),
}

struct Hints {
    output: Output,
    tags: Vec<Tag>,
    typed: String,
    /// Move the pointer and switch to the keyboard pointer instead of clicking.
    hand_over: bool,
    style: Style,
    dim: SolidColorBuffer,
    /// Rendered labels at the given scale. Cleared whenever they change.
    texture: RefCell<Option<(f64, TextureBuffer<GlesTexture>)>>,
}

#[derive(Debug, Clone, PartialEq)]
struct Tag {
    label: String,
    /// Where to click.
    target: Point<f64, Logical>,
    geometry: Rectangle<i32, Logical>,
}

#[derive(Debug, Clone, Copy)]
struct Style {
    active: Color,
    background: Color,
    text: Color,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum KeyResult {
    Ignored,
    Changed,
    Close,
    Chosen {
        target: Point<f64, Logical>,
        hand_over: bool,
    },
}

impl PointerHints {
    pub fn new() -> Self {
        Self {
            state: HintsState::Closed,
            blur: BackgroundEffect::new(),
            search: 0,
        }
    }

    pub fn is_open(&self) -> bool {
        !matches!(self.state, HintsState::Closed)
    }

    /// Whether an open UI handles this key. Function and media keys remain available for binds.
    pub fn takes_key(&self, key: Keysym) -> bool {
        self.is_open()
            && (matches!(
                key,
                Keysym::Escape | Keysym::Tab | Keysym::ISO_Left_Tab | Keysym::BackSpace
            ) || key.key_char().is_some_and(|c| !c.is_control()))
    }

    /// Returns the output that needs a redraw.
    pub fn close(&mut self) -> Option<Output> {
        match std::mem::replace(&mut self.state, HintsState::Closed) {
            HintsState::Closed => None,
            HintsState::Searching(output) => Some(output),
            HintsState::Open(hints) => Some(hints.output),
        }
    }

    pub fn render(
        &self,
        ctx: RenderCtx<GlesRenderer>,
        output: &Output,
        push: &mut dyn FnMut(PointerHintsRenderElement),
    ) {
        let HintsState::Open(hints) = &self.state else {
            return;
        };
        if hints.output != *output {
            return;
        }
        let _span = tracy_client::span!("PointerHints::render");

        let scale = output.current_scale().fractional_scale();
        let size = output_size(output);

        let mut texture = hints.texture.borrow_mut();
        if !matches!(&*texture, Some((s, _)) if *s == scale) {
            match hints.draw(ctx.renderer, size, scale) {
                Ok(buffer) => *texture = Some((scale, buffer)),
                Err(err) => {
                    warn!("error drawing pointer hints: {err:?}");
                    return;
                }
            }
        }
        let (_, buffer) = texture.as_ref().unwrap();

        let elem = TextureRenderElement::from_texture_buffer(
            buffer.clone(),
            Point::from((0., 0.)),
            1.,
            None,
            None,
            Kind::Unspecified,
        );
        push(PrimaryGpuTextureRenderElement(elem).into());

        // One effect for all labels, so that the screen is blurred once no matter how many there
        // are.
        let params = RenderParams {
            geometry: Rectangle::from_size(size),
            subregion: Some(TransformedRegion {
                rects: Arc::new(
                    hints
                        .visible()
                        .flat_map(|tag| rounded(tag.geometry))
                        .collect(),
                ),
                scale: Scale::from(1.),
                offset: Point::from((0., 0.)),
            }),
            clip: None,
            scale,
        };
        self.blur
            .render(ctx, None, params, XrayPos::default(), &mut |elem| {
                push(elem.into())
            });

        let elem = SolidColorRenderElement::from_buffer(
            &hints.dim,
            Point::from((0., 0.)),
            1.,
            Kind::Unspecified,
        );
        push(elem.into());
    }
}

impl Hints {
    fn visible(&self) -> impl Iterator<Item = &Tag> {
        self.tags
            .iter()
            .filter(|tag| tag.label.starts_with(&self.typed))
    }

    fn handle_key(&mut self, key: Keysym) -> KeyResult {
        match key {
            Keysym::Escape => return KeyResult::Close,
            Keysym::Tab | Keysym::ISO_Left_Tab => {
                self.hand_over = !self.hand_over;
                return KeyResult::Changed;
            }
            Keysym::BackSpace => {
                return if self.typed.pop().is_some() {
                    KeyResult::Changed
                } else {
                    KeyResult::Ignored
                };
            }
            _ => (),
        }

        let Some(c) = key.key_char() else {
            return KeyResult::Ignored;
        };
        self.typed.extend(c.to_lowercase());

        if self.visible().next().is_none() {
            // Ignore typos.
            self.typed.pop();
            return KeyResult::Ignored;
        }
        if let Some(tag) = self.tags.iter().find(|tag| tag.label == self.typed) {
            return KeyResult::Chosen {
                target: tag.target,
                hand_over: self.hand_over,
            };
        }
        KeyResult::Changed
    }

    fn draw(
        &self,
        renderer: &mut GlesRenderer,
        size: Size<f64, Logical>,
        scale: f64,
    ) -> anyhow::Result<TextureBuffer<GlesTexture>> {
        let size = size.to_physical_precise_round::<_, i32>(scale);
        let surface = ImageSurface::create(cairo::Format::ARgb32, size.w, size.h)?;
        let cr = cairo::Context::new(&surface)?;
        cr.scale(scale, scale);

        let layout = pangocairo::functions::create_layout(&cr);
        layout.context().set_round_glyph_positions(false);
        layout.set_font_description(Some(&FontDescription::from_string(FONT)));

        let set_color = |color: Color, alpha: f32| {
            let [r, g, b, a] = color.to_array_unpremul().map(f64::from);
            cr.set_source_rgba(r, g, b, a * f64::from(alpha));
        };
        let Style {
            active,
            background,
            text,
        } = self.style;

        for tag in self.visible() {
            let geo = tag.geometry.to_f64();

            // Half a pixel inside, so that the border is sharp.
            let (x, y) = (geo.loc.x + 0.5, geo.loc.y + 0.5);
            let (w, h) = (geo.size.w - 1., geo.size.h - 1.);
            let r = f64::from(TAG_RADIUS);
            cr.new_sub_path();
            cr.arc(x + w - r, y + r, r, -FRAC_PI_2, 0.);
            cr.arc(x + w - r, y + h - r, r, 0., FRAC_PI_2);
            cr.arc(x + r, y + h - r, r, FRAC_PI_2, PI);
            cr.arc(x + r, y + r, r, PI, PI + FRAC_PI_2);
            cr.close_path();
            set_color(background, 1.);
            cr.fill_preserve()?;
            set_color(active, 1.);
            // Thicker when a label moves the pointer instead of clicking.
            cr.set_line_width(if self.hand_over { 2. } else { 1. });
            cr.stroke()?;

            layout.set_text(&tag.label.to_uppercase());
            let attrs = AttrList::new();
            if !self.typed.is_empty() {
                let mut faded =
                    AttrInt::new_foreground_alpha((f32::from(u16::MAX) * TYPED_ALPHA) as u16);
                faded.set_start_index(0);
                faded.set_end_index(self.typed.to_uppercase().len() as u32);
                attrs.insert(faded);
            }
            layout.set_attributes(Some(&attrs));
            let (ink, _) = layout.extents();
            let to_px = |v: i32| f64::from(v) / f64::from(pangocairo::pango::SCALE);
            cr.move_to(
                geo.loc.x + (geo.size.w - to_px(ink.width())) / 2. - to_px(ink.x()),
                geo.loc.y + (geo.size.h - to_px(ink.height())) / 2. - to_px(ink.y()),
            );
            set_color(text, 1.);
            pangocairo::functions::show_layout(&cr, &layout);
        }

        drop(layout);
        drop(cr);
        let data = surface.take_data().context("error taking surface data")?;
        let buffer = MemoryBuffer::new(
            data.to_vec(),
            Fourcc::Argb8888,
            (size.w, size.h),
            scale,
            Transform::Normal,
        );
        TextureBuffer::from_memory_buffer(renderer, &buffer).context("error importing texture")
    }
}

/// Splits a rectangle with rounded corners into plain ones.
///
/// The corners are stepped, but the smooth border is drawn over them.
fn rounded(geo: Rectangle<i32, Logical>) -> impl Iterator<Item = Rectangle<i32, Logical>> {
    let row = move |y: i32| {
        // Distance from the center of the row to the center of the corner circle.
        let dy = f64::from(TAG_RADIUS) - f64::from(y) - 0.5;
        let r = f64::from(TAG_RADIUS);
        let inset = (r - (r * r - dy * dy).sqrt()).round() as i32;
        let size = Size::from((geo.size.w - inset * 2, 1));
        [y, geo.size.h - 1 - y].map(|y| Rectangle::new(geo.loc + Point::from((inset, y)), size))
    };
    let middle = Rectangle::new(
        geo.loc + Point::from((0, TAG_RADIUS)),
        Size::from((geo.size.w, geo.size.h - TAG_RADIUS * 2)),
    );
    (0..TAG_RADIUS).flat_map(row).chain([middle])
}

/// Makes labels such that none is a beginning of another, with the shortest and the most convenient
/// ones first.
fn make_labels(count: usize, symbols: &str) -> Vec<String> {
    let symbols: Vec<char> = symbols.chars().collect();
    let n = symbols.len();
    // Every symbol that starts longer labels isn't a label itself, but adds n of them.
    let prefixes = count.saturating_sub(n).div_ceil(n - 1).min(n);
    let (single, first) = symbols.split_at(n - prefixes);

    let single = single.iter().map(|c| c.to_string());
    let double = first
        .iter()
        .flat_map(|a| symbols.iter().map(move |b| format!("{a}{b}")));
    single.chain(double).take(count).collect()
}

/// Labels targets, which must be sorted by importance.
fn place_tags(targets: &[Area], size: Size<i32, Logical>, symbols: &str) -> Vec<Tag> {
    let labels = make_labels(targets.len(), symbols);

    let mut tags: Vec<Tag> = Vec::with_capacity(labels.len());
    for (area, label) in targets.iter().zip(labels) {
        let (x, y) = area.center();
        let tag_size = Size::from((
            TAG_PADDING * 2 + CHAR_WIDTH * label.chars().count() as i32,
            TAG_HEIGHT,
        ));

        // Put the label where it hides the least, preferably to the left like a list marker.
        let (w, h) = (f64::from(tag_size.w), f64::from(tag_size.h));
        let (left, right) = (area.x + w / 2. - 4., area.x + area.w - w / 2. + 4.);
        let (above, below) = (area.y - h / 2. + 4., area.y + area.h + h / 2. - 4.);
        let spots = [
            (area.x - w / 2. + 3., y),
            (area.x + area.w + w / 2. - 3., y),
            (left, above),
            (left, below),
            (right, above),
            (right, below),
            (left.min(x), y),
            (x, y),
        ];
        // There's plenty of space inside of big targets.
        let spots = if area.h > h * 3. {
            &spots[7..]
        } else {
            &spots[..]
        };

        let place = |&(x, y): &(f64, f64)| {
            let loc = Point::from((
                ((x - w / 2.).round() as i32).clamp(0, (size.w - tag_size.w).max(0)),
                ((y - h / 2.).round() as i32).clamp(0, (size.h - tag_size.h).max(0)),
            ));
            Rectangle::new(loc, tag_size)
        };
        let hidden = |geo: &Rectangle<i32, Logical>| {
            let geo = geo.to_f64();
            let overlap = |other: Rectangle<f64, Logical>| {
                geo.intersection(other)
                    .map_or(0., |common| common.size.w * common.size.h)
            };
            let targets = targets.iter().map(|area| {
                overlap(Rectangle::new(
                    Point::from((area.x, area.y)),
                    Size::from((area.w, area.h)),
                ))
            });
            // Hiding another label is much worse, since then it can't be read.
            let tags = tags.iter().map(|tag| overlap(tag.geometry.to_f64()) * 20.);
            targets.chain(tags).sum::<f64>()
        };
        let geometry = spots
            .iter()
            .map(place)
            .enumerate()
            // Small differences aren't worth an unusual place.
            .min_by_key(|(i, geo)| hidden(geo) as i32 + *i as i32 * 12)
            .map(|(_, geo)| geo)
            .unwrap();

        tags.push(Tag {
            label,
            target: Point::from((x, y)),
            geometry,
        });
    }
    tags
}

/// Orders targets by importance and drops the ones that lead to the same place.
///
/// `known` are targets that aren't guesses. They replace everything found inside of them.
fn sort_targets(known: Vec<Area>, mut found: Vec<Area>, pointer: Point<f64, Logical>) -> Vec<Area> {
    found.retain(|area| !known.iter().any(|known| known.contains(area.center())));
    // Give the shortest labels to targets near the pointer.
    let distance = |area: &Area| {
        let (x, y) = area.center();
        (x - pointer.x).hypot(y - pointer.y)
    };
    found.sort_by(|a, b| distance(a).total_cmp(&distance(b)));

    let mut targets: Vec<Area> = Vec::new();
    for area in known.into_iter().chain(found) {
        let (x, y) = area.center();
        let is_same = |other: &Area| {
            let (ox, oy) = other.center();
            (x - ox).abs() < MIN_DISTANCE && (y - oy).abs() < MIN_DISTANCE
        };
        if !targets.iter().any(is_same) {
            targets.push(area);
        }
    }
    targets
}

impl State {
    pub fn toggle_pointer_hints(&mut self) {
        if self.close_pointer_hints() {
            return;
        }
        if self.niri.is_locked()
            || self.niri.screenshot_ui.is_open()
            || self.niri.window_mru_ui.is_open()
            || self.niri.exit_confirm_dialog.is_open()
        {
            return;
        }
        let Some(output) = self.niri.layout.active_output().cloned() else {
            return;
        };

        self.deactivate_keyboard_pointer();

        let picture = self
            .backend
            .with_primary_renderer(|renderer| self.niri.capture_for_hints(renderer, &output));
        let (pixels, width, height) = match picture {
            Some(Ok(picture)) => picture,
            Some(Err(err)) => {
                warn!("error capturing the output for pointer hints: {err:?}");
                return;
            }
            None => return,
        };

        let hints = &mut self.niri.pointer_hints;
        hints.search += 1;
        hints.state = HintsState::Searching(output.clone());
        let search = hints.search;
        let scale = output.current_scale().fractional_scale();

        // This takes longer than a frame, so don't hold up the compositor.
        let (tx, rx) = calloop::channel::sync_channel::<Vec<Area>>(1);
        self.niri
            .event_loop
            .insert_source(rx, move |event, _, state| {
                if let calloop::channel::Event::Msg(found) = event {
                    let hints = &state.niri.pointer_hints;
                    if hints.search == search && matches!(hints.state, HintsState::Searching(_)) {
                        state.open_pointer_hints(found);
                    }
                }
            })
            .unwrap();
        thread::spawn(move || {
            let _ = tx.send(detect::detect(&pixels, width, height, scale));
        });
    }

    /// Returns whether the hints were open.
    pub fn close_pointer_hints(&mut self) -> bool {
        let output = self.niri.pointer_hints.close();
        if let Some(output) = &output {
            if self.niri.output_state.contains_key(output) {
                self.niri.queue_redraw(output);
            }
        }
        output.is_some()
    }

    fn open_pointer_hints(&mut self, found: Vec<Area>) {
        let Some(output) = self.niri.pointer_hints.close() else {
            return;
        };
        // It could have been disconnected.
        let Some(output_geo) = self.niri.global_space.output_geometry(&output) else {
            return;
        };

        let known = self.niri.stage_thumbnails(&output);
        let pointer = self.niri.seat.get_pointer().unwrap().current_location();
        let targets = sort_targets(known, found, pointer - output_geo.loc.to_f64());

        let config = self.niri.config.borrow();
        let hints_config = &config.pointer_hints;
        let tags = place_tags(&targets, output_geo.size, &hints_config.symbols);
        let style = Style {
            active: hints_config
                .active_color
                .unwrap_or(config.layout.border.active_color),
            background: hints_config.background_color,
            text: hints_config.text_color,
        };
        let blur_config = config.blur;
        drop(config);

        if tags.is_empty() {
            debug!("no targets for pointer hints");
            return;
        }

        let hints = &mut self.niri.pointer_hints;
        hints.blur.update_config(blur_config);
        hints.blur.update_render_elements(
            CornerRadius::default(),
            niri_config::BackgroundEffect {
                blur: Some(true),
                // Blur what is really behind the labels rather than the wallpaper.
                xray: Some(false),
                ..Default::default()
            },
            false,
        );
        hints.blur.damage();
        hints.state = HintsState::Open(Hints {
            dim: SolidColorBuffer::new(output_size(&output), DIM_COLOR),
            output: output.clone(),
            tags,
            typed: String::new(),
            hand_over: false,
            style,
            texture: RefCell::new(None),
        });
        self.niri.queue_redraw(&output);
    }

    /// `right` is whether to make a right click.
    pub fn pointer_hints_handle_key(&mut self, key: Keysym, right: bool) {
        let hints = &mut self.niri.pointer_hints;
        let (output, result) = match &mut hints.state {
            HintsState::Closed => return,
            HintsState::Searching(_) => {
                if key == Keysym::Escape {
                    self.close_pointer_hints();
                }
                return;
            }
            HintsState::Open(open) => {
                let result = open.handle_key(key);
                if result == KeyResult::Changed {
                    open.texture.replace(None);
                    hints.blur.damage();
                }
                (open.output.clone(), result)
            }
        };

        match result {
            KeyResult::Ignored => (),
            KeyResult::Changed => self.niri.queue_redraw(&output),
            KeyResult::Close => {
                self.close_pointer_hints();
            }
            KeyResult::Chosen { target, hand_over } => {
                self.close_pointer_hints();
                let Some(output_geo) = self.niri.global_space.output_geometry(&output) else {
                    return;
                };

                // A hidden pointer doesn't enter surfaces.
                self.niri.pointer_visibility = PointerVisibility::Visible;
                self.move_cursor(output_geo.loc.to_f64() + target);
                if hand_over {
                    self.activate_keyboard_pointer();
                } else {
                    self.keyboard_pointer_click(if right { BTN_RIGHT } else { BTN_LEFT });
                }
            }
        }
    }
}

impl Niri {
    /// Takes a picture of an output without the pointer.
    fn capture_for_hints(
        &mut self,
        renderer: &mut GlesRenderer,
        output: &Output,
    ) -> anyhow::Result<(Vec<u8>, usize, usize)> {
        let _span = tracy_client::span!("Niri::capture_for_hints");

        self.update_render_elements(Some(output));

        let mode = output.current_mode().context("output has no mode")?;
        let size = output.current_transform().transform_size(mode.size);
        let scale = Scale::from(output.current_scale().fractional_scale());

        // This picture never leaves the compositor, so there's no need to block out anything.
        let ctx = RenderCtx {
            renderer,
            target: RenderTarget::Output,
            xray: None,
        };
        let elements = self.render_to_vec(ctx, output, false);
        let pixels = render_to_vec(
            renderer,
            size,
            scale,
            Transform::Normal,
            Fourcc::Abgr8888,
            elements.iter().rev(),
        )?;
        Ok((pixels, size.w as usize, size.h as usize))
    }

    /// Visible Stage Manager thumbnails, which are always one target each.
    fn stage_thumbnails(&self, output: &Output) -> Vec<Area> {
        let Some(mon) = self.layout.monitor_for_output(output) else {
            return Vec::new();
        };
        // Everything is somewhere else then.
        if self.layout.is_overview_open() || self.viewport_zoom_active_on_output(output) {
            return Vec::new();
        }
        let output_loc = self.global_space.output_geometry(output).unwrap().loc;

        let ws = mon.active_workspace_ref();
        ws.tiles_with_render_positions()
            .filter(|(tile, _, _)| {
                tile.is_stage_manager_cast()
                    && !tile.is_stage_manager_strip_inert()
                    && ws.is_stage_manager_strip_window(&tile.window().window)
            })
            .map(|(tile, pos, _)| {
                let mut geo = tile
                    .stage_manager_thumb_clip()
                    .unwrap_or_else(|| Rectangle::from_size(tile.tile_size()));
                geo.loc += pos;
                (tile, geo)
            })
            // Skip the ones covered by something, like a panel.
            .filter(|(tile, geo)| {
                let center = geo.loc + geo.size.downscale(2.).to_point();
                self.contents_under(output_loc.to_f64() + center)
                    .window
                    .is_some_and(|(window, _)| window == tile.window().window)
            })
            .map(|(_, geo)| Area {
                x: geo.loc.x,
                y: geo.loc.y,
                w: geo.size.w,
                h: geo.size.h,
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn area(x: f64, y: f64, w: f64, h: f64) -> Area {
        Area { x, y, w, h }
    }

    fn hints(count: usize, symbols: &str) -> Hints {
        let targets: Vec<_> = (0..count)
            .map(|i| area(100. * (i % 10) as f64, 50. * (i / 10) as f64, 60., 20.))
            .collect();
        let color = Color::default();
        Hints {
            output: Output::new(
                String::new(),
                smithay::output::PhysicalProperties {
                    size: Size::from((0, 0)),
                    subpixel: smithay::output::Subpixel::Unknown,
                    make: String::new(),
                    model: String::new(),
                    serial_number: String::new(),
                },
            ),
            tags: place_tags(&targets, Size::from((1920, 1080)), symbols),
            typed: String::new(),
            hand_over: false,
            style: Style {
                active: color,
                background: color,
                text: color,
            },
            dim: SolidColorBuffer::new((1., 1.), DIM_COLOR),
            texture: RefCell::new(None),
        }
    }

    #[test]
    fn labels_are_short_and_unambiguous() {
        for symbols in ["ab", "asdf", "asdfghjklqwertyuiopzxcvbnm"] {
            let n = symbols.len();
            for count in 0..=n * n + 5 {
                let labels = make_labels(count, symbols);
                assert_eq!(labels.len(), count.min(n * n));
                for (i, a) in labels.iter().enumerate() {
                    assert!(a.len() <= if count <= n { 1 } else { 2 });
                    for b in &labels[i + 1..] {
                        assert!(!a.starts_with(b) && !b.starts_with(a), "{a} {b}");
                    }
                }
            }
        }
    }

    #[test]
    fn tags_dont_overlap_when_there_is_room() {
        // Neighboring icon and text, like in a menu.
        let targets = [
            area(10., 10., 20., 20.),
            area(32., 10., 80., 20.),
            area(10., 40., 20., 20.),
            area(1900., 1060., 20., 20.),
        ];
        let tags = place_tags(&targets, Size::from((1920, 1080)), "asdf");
        let screen = Rectangle::from_size(Size::from((1920, 1080)));
        for (i, tag) in tags.iter().enumerate() {
            assert!(screen.contains_rect(tag.geometry));
            for other in &tags[i + 1..] {
                assert!(!tag.geometry.overlaps(other.geometry));
            }
        }
    }

    #[test]
    fn typing_narrows_down_and_chooses() {
        // 3 symbols and 5 targets: "a" and "s" alone, the rest start with "d".
        let mut hints = hints(4, "asd");
        let labels: Vec<_> = hints.tags.iter().map(|tag| tag.label.clone()).collect();
        assert_eq!(labels, ["a", "s", "da", "ds"]);

        assert_eq!(hints.handle_key(Keysym::x), KeyResult::Ignored);
        assert_eq!(hints.handle_key(Keysym::d), KeyResult::Changed);
        assert_eq!(hints.visible().count(), 2);
        // There's no such label.
        assert_eq!(hints.handle_key(Keysym::d), KeyResult::Ignored);
        assert_eq!(hints.handle_key(Keysym::BackSpace), KeyResult::Changed);
        assert_eq!(hints.visible().count(), 4);

        assert_eq!(hints.handle_key(Keysym::d), KeyResult::Changed);
        assert_eq!(hints.handle_key(Keysym::Tab), KeyResult::Changed);
        let target = hints.tags[3].target;
        assert_eq!(
            hints.handle_key(Keysym::S),
            KeyResult::Chosen {
                target,
                hand_over: true
            }
        );
        assert_eq!(hints.handle_key(Keysym::Escape), KeyResult::Close);
    }

    #[test]
    fn only_typing_keys_are_taken() {
        let mut ui = PointerHints::new();
        assert!(!ui.takes_key(Keysym::a));

        ui.state = HintsState::Open(hints(3, "asd"));
        for key in [
            Keysym::a,
            Keysym::S,
            Keysym::_1,
            Keysym::Escape,
            Keysym::Tab,
        ] {
            assert!(ui.takes_key(key), "{key:?}");
        }
        for key in [
            Keysym::F12,
            Keysym::Super_L,
            Keysym::Shift_L,
            Keysym::XF86_AudioRaiseVolume,
        ] {
            assert!(!ui.takes_key(key), "{key:?}");
        }
    }

    #[test]
    fn known_targets_replace_what_is_inside() {
        let thumbnail = area(0., 0., 200., 150.);
        let found = vec![
            area(20., 20., 50., 10.),
            area(500., 500., 50., 20.),
            // The same button found twice.
            area(502., 501., 44., 16.),
            area(300., 10., 50., 20.),
        ];
        let targets = sort_targets(vec![thumbnail], found, Point::from((300., 0.)));
        assert_eq!(targets.len(), 3);
        assert_eq!(targets[0], thumbnail);
        // The one near the pointer comes first.
        assert_eq!(targets[1].x, 300.);
    }

    #[test]
    fn blur_region_covers_the_tag_without_corners() {
        let geo = Rectangle::new(Point::from((10, 20)), Size::from((24, 22)));
        let rects: Vec<_> = rounded(geo).collect();
        for (i, rect) in rects.iter().enumerate() {
            assert!(geo.contains_rect(*rect));
            for other in &rects[i + 1..] {
                assert!(!rect.overlaps(*other));
            }
        }
        let rows: i32 = rects.iter().map(|rect| rect.size.h).sum();
        assert_eq!(rows, geo.size.h);
        assert!(!rects.iter().any(|rect| rect.contains(geo.loc)));
    }
}

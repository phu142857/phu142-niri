//! Finds things that look clickable in a screenshot.
//!
//! The approach and the size limits come from the target detection of wl-kbptr
//! (<https://github.com/moverest/wl-kbptr>): find edges, thicken them so that the letters of a word
//! stick together, then look at the bounding boxes of the resulting shapes and at how they nest.
//! It's implemented here without OpenCV.

/// Edge strength at which an edge starts, and down to which it's followed.
const EDGE_HIGH: i32 = 220;
const EDGE_LOW: i32 = 70;

/// Limits for the logical size of a target. Bigger shapes are containers, smaller ones are noise.
const MAX_WIDTH: f64 = 500.;
const MAX_HEIGHT: f64 = 50.;
const MIN_WIDTH: f64 = 7.;
const MIN_HEIGHT: f64 = 2.5;

/// Shapes inside of a target that are flatter than this are lines of an icon.
const MIN_INNER_HEIGHT: f64 = 6.;
/// Shapes centered this close to the target around them lead to the same click.
const SAME_CENTER: f64 = 8.;
/// Square targets up to this size are icon buttons, their contents are a picture.
const MAX_ICON: f64 = 40.;

/// Buttons with a text are at least this wide, so that details of an icon don't count as one.
const MIN_BUTTON_WIDTH: f64 = 32.;

/// Shapes flatter than this are lines: bars of a menu icon, or underlines when they are long.
const MAX_LINE_HEIGHT: f64 = 7.;
const MAX_BAR_WIDTH: f64 = 40.;
/// Things narrower than this times their height are icons or single letters, wider ones are text.
const MIN_TEXT_RATIO: f64 = 1.6;
/// Widest gap between words of one line, relative to its height, and in logical pixels.
const MAX_WORD_GAP: f64 = 0.35;
const MAX_SHORT_GAP: f64 = 4.5;
/// The same next to a longer text, which can't be mistaken for icons side by side.
const MAX_TEXT_GAP: f64 = 0.5;
/// The widest of these gaps next to something that could be an icon.
const MAX_ICON_GAP: f64 = 5.5;
/// Biggest difference between colors of words that belong together, out of 765.
const MAX_WORD_COLOR_DIFF: i32 = 120;

/// Difference between the strongest and the weakest channel from which a color isn't gray.
const MIN_LINK_SATURATION: i32 = 60;

/// Labels of icons can be shorter than other text, but they are still wider than icons.
const MIN_LABEL_RATIO: f64 = 1.2;
const MIN_LABEL_WIDTH: f64 = 19.;
/// Widest gap between an icon and its label, and the biggest height of both.
const MAX_LABEL_GAP: f64 = 12.;
/// The same when there are no other icons to the left of it for this long, unlike in a toolbar.
const MAX_LONE_LABEL_GAP: f64 = 17.;
const MIN_LONE_GAP: f64 = 24.;
const MAX_LABEL_HEIGHT: f64 = 32.;

/// Icons can be as wide as a short word, but they should be closer to their label then.
const MAX_WIDE_ICON: f64 = 28.;
const MAX_WIDE_ICON_GAP: f64 = 8.;
/// The same for an icon above its label, and the biggest distance between their centers.
const MAX_ICON_ABOVE_GAP: f64 = 18.;
const MAX_ICON_ABOVE_SHIFT: f64 = 4.;
/// Labels below an icon are at most this wide.
const MAX_LABEL_BELOW_WIDTH: f64 = 140.;

/// Parts of an icon are this close to each other, and it isn't bigger than this in total.
const MAX_PART_GAP: f64 = 3.;
const MAX_JOINED_ICON: f64 = 30.;

/// Limits for the arrow of a dropdown button.
const MAX_CARET_WIDTH: f64 = 16.;
const MAX_CARET_HEIGHT: f64 = 10.5;
const MAX_CARET_GAP: f64 = 18.;

/// Lone strokes up to this width are separators.
const MAX_STROKE_WIDTH: f64 = 8.5;

/// Limits for a counter after a label, and the least difference of its background out of 765.
const MAX_BADGE_WIDTH: f64 = 36.;
const MAX_BADGE_GAP: f64 = 17.;
const MIN_BADGE_COLOR_DIFF: i32 = 15;

/// Lines of a paragraph are at least this wide, except for the last one. Entries of a menu that are
/// this close to each other usually aren't.
const MIN_LINE_WIDTH: f64 = 120.;
/// Width of a line relative to the widest one above it, at which the paragraph continues.
const MIN_FULL_LINE: f64 = 0.7;
/// Widest gap between lines of a paragraph, relative to their height.
const MAX_LINE_GAP: f64 = 0.45;
/// The same for lines that are too long to be in a menu, and the width from which they are.
const MAX_LONG_LINE_GAP: f64 = 0.8;
const LONG_LINE_WIDTH: f64 = 300.;

/// Lone dots up to this size are bullets and status lights.
const MAX_DOT: f64 = 10.5;

/// Weakest contrast of a target, out of 765. Less is the shade of a panel.
const MIN_CONTRAST: i32 = 60;

/// Part of the surroundings of a target that may be uneven, more means that it's in a photo.
const MAX_UNEVEN: f64 = 0.15;
/// Difference between neighboring pixels at which they are uneven, out of 765.
const UNEVEN_DIFF: i32 = 24;

/// Rectangle in logical pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Area {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl Area {
    pub fn center(&self) -> (f64, f64) {
        (self.x + self.w / 2., self.y + self.h / 2.)
    }

    fn right(&self) -> f64 {
        self.x + self.w
    }

    fn bottom(&self) -> f64 {
        self.y + self.h
    }

    fn is_text(&self) -> bool {
        self.w > self.h * MIN_TEXT_RATIO && self.h >= MAX_LINE_HEIGHT
    }

    /// Whether most of the smaller height is shared.
    fn is_beside(&self, other: &Area) -> bool {
        let overlap = self.bottom().min(other.bottom()) - self.y.max(other.y);
        overlap >= self.h.min(other.h) * 0.6
    }

    /// Grows to include the other area.
    fn include(&mut self, other: &Area) {
        let (right, bottom) = (
            self.right().max(other.right()),
            self.bottom().max(other.bottom()),
        );
        self.x = self.x.min(other.x);
        self.y = self.y.min(other.y);
        self.w = right - self.x;
        self.h = bottom - self.y;
    }

    pub fn contains(&self, (x, y): (f64, f64)) -> bool {
        self.x <= x && x < self.x + self.w && self.y <= y && y < self.y + self.h
    }
}

/// Finds targets in RGBx pixels of an output with the given scale.
pub fn detect(pixels: &[u8], width: usize, height: usize, scale: f64) -> Vec<Area> {
    if width < 3 || height < 3 || pixels.len() < width * height * 4 {
        return Vec::new();
    }

    let gray: Vec<u8> = pixels
        .chunks_exact(4)
        .take(width * height)
        .map(|p| ((u32::from(p[0]) * 77 + u32::from(p[1]) * 150 + u32::from(p[2]) * 29) >> 8) as u8)
        .collect();
    let mut mask = edges(&gray, width, height);

    let reach = |size: f64| (size * scale).round().max(1.) as usize;
    dilate(&mut mask, width, height, reach(3.5), reach(2.));

    let picture = Picture {
        pixels,
        width,
        height,
        scale,
    };
    let mut targets: Vec<Target> = pick_targets(&shapes(&mask, width, height), scale)
        .into_iter()
        .filter(|shape| !is_divider(&shape.area) && !picture.is_photo(&shape.area))
        .map(|shape| Target {
            area: shape.area,
            outer: shape.outer,
            kind: if shape.has_text {
                Kind::Button
            } else {
                Kind::Other
            },
            ink: picture.ink_color(&shape.area),
            background: picture.background(&shape.area),
            has_icon: false,
        })
        .collect();

    targets.retain(|target| color_diff(target.ink, target.background) >= MIN_CONTRAST);
    let mut targets = join_words(join_icon_parts(join_bars(targets)));
    targets.retain(|target| !picture.is_punctuation(&target.area));
    let targets = join_paragraphs(drop_text_around_links(join_buttons(targets)));
    drop_nested(targets)
        .into_iter()
        .map(|target| target.area)
        .collect()
}

#[derive(Debug)]
struct Target {
    area: Area,
    /// Index of the target around this one.
    outer: Option<usize>,
    kind: Kind,
    ink: [i32; 3],
    background: [i32; 3],
    /// Whether it's a text along with its icon.
    has_icon: bool,
}

impl Target {
    /// Neither a text nor a button with one.
    fn is_icon(&self) -> bool {
        !self.area.is_text() && self.kind == Kind::Other && !self.has_icon
    }

    /// Also for icons that are as wide as a short word.
    fn could_be_icon(&self) -> bool {
        self.is_icon()
            || (self.kind == Kind::Other && !self.has_icon && self.area.w <= MAX_WIDE_ICON)
    }

    fn is_label(&self) -> bool {
        let area = &self.area;
        self.kind == Kind::Other
            && area.w > area.h * MIN_LABEL_RATIO
            && area.w >= MIN_LABEL_WIDTH
            && area.h >= MAX_LINE_HEIGHT
    }

    fn is_caret(&self) -> bool {
        let area = &self.area;
        self.kind == Kind::Other
            && area.w <= MAX_CARET_WIDTH
            && area.h <= MAX_CARET_HEIGHT
            && area.w > area.h
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Kind {
    /// Something with a text inside.
    Button,
    /// Several lines of text.
    Paragraph,
    Other,
}

/// Found by [`pick_targets`].
struct Picked {
    area: Area,
    /// Index of the target around this one.
    outer: Option<usize>,
    has_text: bool,
}

fn is_divider(area: &Area) -> bool {
    area.h < MAX_LINE_HEIGHT + 3. && area.w > MAX_BAR_WIDTH.max(area.h * 8.)
}

fn saturation(color: [i32; 3]) -> i32 {
    color.iter().max().unwrap() - color.iter().min().unwrap()
}

fn color_diff(a: [i32; 3], b: [i32; 3]) -> i32 {
    a.iter().zip(b).map(|(a, b)| (a - b).abs()).sum()
}

struct Picture<'a> {
    pixels: &'a [u8],
    width: usize,
    height: usize,
    scale: f64,
}

impl Picture<'_> {
    fn at(&self, x: usize, y: usize) -> [i32; 3] {
        let p = &self.pixels[(y * self.width + x) * 4..];
        [i32::from(p[0]), i32::from(p[1]), i32::from(p[2])]
    }

    /// Bounds in pixels: left, top, right, bottom. The last two are exclusive.
    fn bounds(&self, area: &Area) -> [usize; 4] {
        let px = |v: f64| (v * self.scale).round() as usize;
        let x0 = px(area.x).min(self.width - 1);
        let y0 = px(area.y).min(self.height - 1);
        let x1 = px(area.right()).clamp(x0 + 1, self.width);
        let y1 = px(area.bottom()).clamp(y0 + 1, self.height);
        [x0, y0, x1, y1]
    }

    /// The first pixel is outside of the shape, since shapes are thickened.
    fn background(&self, area: &Area) -> [i32; 3] {
        let [x0, y0, ..] = self.bounds(area);
        self.at(x0, y0)
    }

    /// The usual color among the ones that stand out from the background, the text color for words.
    fn ink_color(&self, area: &Area) -> [i32; 3] {
        let [x0, y0, x1, y1] = self.bounds(area);
        let background = self.background(area);
        let colors = || {
            (y0..y1)
                .flat_map(|y| (x0..x1).map(move |x| (x, y)))
                .map(|(x, y)| self.at(x, y))
        };
        let contrast = colors().map(|c| color_diff(c, background)).max();
        let contrast = contrast.unwrap_or(0);

        // Edges of letters are smooth, so take the average of the strong pixels, and then only the
        // ones around it. This way a period after a link doesn't matter.
        let average = |keep: &dyn Fn([i32; 3]) -> bool| {
            let (mut sum, mut count) = ([0; 3], 0);
            for color in colors().filter(|color| keep(*color)) {
                for (sum, value) in sum.iter_mut().zip(color) {
                    *sum += value;
                }
                count += 1;
            }
            (count > 0).then(|| sum.map(|sum| sum / count))
        };
        let is_strong = |color| color_diff(color, background) * 100 >= contrast * 45;
        let rough = average(&is_strong).unwrap_or(background);
        average(&|color| is_strong(color) && color_diff(color, rough) < MAX_WORD_COLOR_DIFF)
            .unwrap_or(rough)
    }

    /// Whether the area is a part of a photo. Things in an interface are on an even background,
    /// while in a photo there's always something going on around.
    fn is_photo(&self, area: &Area) -> bool {
        let [x0, y0, x1, y1] = self.bounds(area);
        let (x0, y0) = (x0.saturating_sub(1), y0.saturating_sub(1));
        let (x1, y1) = (x1.min(self.width - 1), y1.min(self.height - 1));

        let mut uneven = 0;
        let mut total = 0;
        let mut look = |line: &mut dyn Iterator<Item = [i32; 3]>| {
            let mut prev = None;
            for color in line {
                if prev.is_some_and(|prev| color_diff(prev, color) > UNEVEN_DIFF) {
                    uneven += 1;
                }
                total += 1;
                prev = Some(color);
            }
        };
        look(&mut (x0..=x1).map(|x| self.at(x, y0)));
        look(&mut (x0..=x1).map(|x| self.at(x, y1)));
        look(&mut (y0..=y1).map(|y| self.at(x0, y)));
        look(&mut (y0..=y1).map(|y| self.at(x1, y)));
        f64::from(uneven) > f64::from(total) * MAX_UNEVEN
    }

    /// Whether the area is a lone dash, tilde, bullet or slash.
    fn is_punctuation(&self, area: &Area) -> bool {
        if area.w <= MAX_DOT && area.h <= MAX_DOT && (area.w - area.h).abs() <= 2. {
            return true;
        }
        if area.w <= MAX_STROKE_WIDTH && area.h > area.w * 1.3 {
            return true;
        }
        if area.h >= MAX_LINE_HEIGHT || area.w < area.h * MIN_TEXT_RATIO {
            return false;
        }

        // Three dots are a menu button though.
        let [x0, y0, x1, y1] = self.bounds(area);
        let (background, ink) = (self.at(x0, y0), self.ink_color(area));
        let is_ink = |x: usize| {
            (y0..y1).any(|y| {
                let color = self.at(x, y);
                color_diff(color, ink) < color_diff(color, background)
            })
        };
        let dots = (x0 + 1..x1).filter(|x| is_ink(*x) && !is_ink(*x - 1));
        dots.count() < 3
    }
}

/// Joins words of the same color that follow each other on a line, like in "Pull requests". Links
/// inside of a text have their own color, so they remain separate.
fn join_words(mut words: Vec<Target>) -> Vec<Target> {
    words.sort_by(|a, b| a.area.x.total_cmp(&b.area.x));

    let mut lines: Vec<Target> = Vec::new();
    for word in words {
        let area = word.area;
        let line = lines.iter_mut().rev().find(|line| {
            let l = &line.area;
            let gap = area.x - l.right();
            let (low, high) = (l.h.min(area.h), l.h.max(area.h));
            // Dashes in the middle of a line are flat, but they are a part of it too.
            let is_dash = |a: &Area, text: &Area| {
                a.h < MAX_LINE_HEIGHT
                    && a.w > a.h * 1.3
                    && text.is_text()
                    && (a.center().1 - text.center().1).abs() < text.h * 0.2
            };
            let has_dash = is_dash(l, &area) || is_dash(&area, l);
            let is_same_size = high <= low * 2. || has_dash;
            let max_gap = match (l.is_text(), area.is_text()) {
                (true, true) => high * MAX_TEXT_GAP,
                _ if has_dash => high * MAX_TEXT_GAP,
                (false, false) => (high * MAX_WORD_GAP).min(MAX_SHORT_GAP),
                _ => (high * MAX_TEXT_GAP).min(MAX_ICON_GAP),
            };
            // Not when one is inside of the other.
            line.outer == word.outer
                && line.kind != Kind::Button
                && word.kind != Kind::Button
                && gap > -MIN_WIDTH
                && gap <= max_gap
                && l.is_beside(&area)
                && is_same_size
                && color_diff(line.ink, word.ink) <= MAX_WORD_COLOR_DIFF
        });

        if let Some(line) = line {
            line.area.include(&area);
        } else {
            lines.push(word);
        }
    }
    lines
}

/// Joins the parts of an icon, like the waves of a Wi-Fi one.
fn join_icon_parts(targets: Vec<Target>) -> Vec<Target> {
    let mut joined: Vec<Target> = Vec::new();
    for mut target in targets {
        // The new part may connect several others.
        while let Some(idx) = joined.iter().position(|other| {
            let (a, b) = (&target.area, &other.area);
            let gap_x = (a.x - b.right()).max(b.x - a.right());
            let gap_y = (a.y - b.bottom()).max(b.y - a.bottom());
            let mut all = *a;
            all.include(b);
            // Parts beside each other could be letters.
            target.outer == other.outer
                && gap_x < 0.
                && gap_y <= MAX_PART_GAP
                && all.w <= MAX_JOINED_ICON
                && all.h <= MAX_JOINED_ICON
                && all.w <= all.h * MIN_TEXT_RATIO
        }) {
            target.area.include(&joined.swap_remove(idx).area);
        }
        joined.push(target);
    }
    joined
}

/// Joins things that make up a single button.
fn join_buttons(targets: Vec<Target>) -> Vec<Target> {
    let targets = join_tiles(targets);
    // The first time may only join a short word, like the number in "12 Branches".
    let targets = join_labels(join_labels(targets));
    let targets = join_icons_above(targets);
    join_ends(targets)
}

/// Joins an icon with a title and a subtitle to the right of it.
fn join_tiles(mut targets: Vec<Target>) -> Vec<Target> {
    let mut idx = 0;
    while idx < targets.len() {
        let icon = &targets[idx];
        let i = icon.area;
        let reach = (i.h / 2.).max(12.);
        let is_line = |target: &Target| {
            let gap = target.area.x - i.right();
            target.outer == icon.outer
                && target.is_label()
                && (-1. ..=MAX_BADGE_GAP).contains(&gap)
                && target.area.y > i.y - reach
                && target.area.bottom() < i.bottom() + reach
        };
        let lines: Vec<usize> = if icon.could_be_icon() && i.h >= MAX_LINE_HEIGHT * 1.5 {
            (0..targets.len())
                .filter(|other| *other != idx && is_line(&targets[*other]))
                .collect()
        } else {
            Vec::new()
        };

        if let &[a, b] = &lines[..] {
            let (a, b) = (targets[a].area, targets[b].area);
            let gap = (a.y - b.bottom()).max(b.y - a.bottom());
            let mut text = a;
            text.include(&b);
            if (a.x - b.x).abs() < 4.
                && (-3. ..=a.h.min(b.h) * MAX_LONG_LINE_GAP).contains(&gap)
                && (text.center().1 - i.center().1).abs() < 8.
            {
                let ink = targets[lines[0]].ink;
                let tile = &mut targets[idx];
                tile.area.include(&text);
                tile.ink = ink;
                tile.has_icon = true;
                targets.remove(lines[1]);
                targets.remove(lines[0]);
                // Indices have changed. There's nothing to join with the tile itself.
                idx = 0;
                continue;
            }
        }
        idx += 1;
    }
    targets
}

/// Joins icons with the text to the right of them, since both do the same.
fn join_labels(mut targets: Vec<Target>) -> Vec<Target> {
    targets.sort_by(|a, b| a.area.x.total_cmp(&b.area.x));

    let mut joined: Vec<Target> = Vec::new();
    for target in targets {
        let area = target.area;
        let is_icon_of = |icon: &Target| {
            let i = &icon.area;
            let max_gap = if icon.is_icon() {
                MAX_LONE_LABEL_GAP
            } else {
                MAX_WIDE_ICON_GAP
            };
            (target.is_label() && !target.has_icon)
                && icon.could_be_icon()
                && icon.outer == target.outer
                && i.h >= MAX_LINE_HEIGHT
                && i.h.max(area.h) <= MAX_LABEL_HEIGHT
                && (-1. ..=max_gap).contains(&(area.x - i.right()))
                && i.is_beside(&area)
        };
        // The closest one, unless it belongs to the text before it, like an arrow.
        let icon = joined.iter().rposition(is_icon_of).filter(|idx| {
            let i = &joined[*idx].area;
            let gap = area.x - i.right();
            !joined.iter().any(|before| {
                let gap_before = i.x - before.area.right();
                let is_close = (before.is_label() && gap_before < gap)
                    || (gap > MAX_LABEL_GAP && gap_before < MIN_LONE_GAP);
                gap_before > -1. && is_close && before.area.is_beside(i)
            })
        });
        if let Some(icon) = icon {
            let icon = &mut joined[icon];
            // Something as low as the text could be a number, with the real icon before it.
            let is_icon = icon.is_icon() && icon.area.h > area.h;
            icon.area.include(&area);
            icon.ink = target.ink;
            icon.has_icon = is_icon;
        } else {
            joined.push(target);
        }
    }
    joined
}

/// Joins icons with the text below them.
fn join_icons_above(targets: Vec<Target>) -> Vec<Target> {
    let (icons, mut joined): (Vec<_>, Vec<_>) = targets
        .into_iter()
        .partition(|target| target.could_be_icon());
    for icon in icons {
        let i = icon.area;
        let label = joined.iter_mut().find(|label| {
            let area = &label.area;
            label.is_label()
                && !label.has_icon
                && label.outer == icon.outer
                && i.w >= MAX_LINE_HEIGHT * 2.
                && i.h >= MAX_LINE_HEIGHT * 1.5
                && area.w <= MAX_LABEL_BELOW_WIDTH
                && area.h <= MAX_LABEL_HEIGHT
                && (i.center().0 - area.center().0).abs() <= MAX_ICON_ABOVE_SHIFT
                && (-1. ..=MAX_ICON_ABOVE_GAP).contains(&(area.y - i.bottom()))
        });
        if let Some(label) = label {
            label.area.include(&i);
            label.has_icon = true;
        } else {
            joined.push(icon);
        }
    }
    joined
}

/// Joins texts with what is at the end of a button: the arrow of a dropdown or a counter.
fn join_ends(mut targets: Vec<Target>) -> Vec<Target> {
    targets.sort_by(|a, b| a.area.x.total_cmp(&b.area.x));

    let mut joined: Vec<Target> = Vec::new();
    for target in targets {
        let area = target.area;
        let is_short = area.w <= MAX_BADGE_WIDTH && target.kind == Kind::Other && !target.has_icon;
        let label = joined.iter_mut().rev().find(|label| {
            let l = &label.area;
            let gap = area.x - l.right();
            let is_badge = is_short
                && gap <= MAX_BADGE_GAP
                && color_diff(label.background, target.background) >= MIN_BADGE_COLOR_DIFF;
            (label.is_label() || label.has_icon)
                && label.kind == Kind::Other
                && label.outer == target.outer
                && l.h <= MAX_LABEL_HEIGHT
                && gap > -1.
                && l.is_beside(&area)
                && ((target.is_caret() && gap <= MAX_CARET_GAP) || is_badge)
        });
        if let Some(label) = label {
            label.area.include(&area);
        } else {
            joined.push(target);
        }
    }
    joined
}

/// Drops the pieces of a text between its links.
fn drop_text_around_links(targets: Vec<Target>) -> Vec<Target> {
    let is_link = |target: &Target| saturation(target.ink) >= MIN_LINK_SATURATION;
    let keep: Vec<bool> = targets
        .iter()
        .map(|target| {
            let area = &target.area;
            target.kind == Kind::Button
                || is_link(target)
                || !targets.iter().any(|link| {
                    let gap = (area.x - link.area.right()).max(link.area.x - area.right());
                    link.kind != Kind::Button
                        && link.area.is_text()
                        && is_link(link)
                        && link.outer == target.outer
                        && gap > -MIN_WIDTH
                        && gap <= link.area.h * MAX_TEXT_GAP
                        && link.area.is_beside(area)
                })
        })
        .collect();
    targets
        .into_iter()
        .zip(keep)
        .filter_map(|(target, keep)| keep.then_some(target))
        .collect()
}

/// Joins lines of a paragraph.
fn join_paragraphs(mut lines: Vec<Target>) -> Vec<Target> {
    struct Paragraph {
        target: Target,
        last: Area,
    }

    lines.sort_by(|a, b| a.area.y.total_cmp(&b.area.y));

    let mut joined: Vec<Paragraph> = Vec::new();
    for line in lines {
        let area = line.area;
        let above = joined.iter_mut().rev().find(|above| {
            let last = &above.last;
            let (low, high) = (last.h.min(area.h), last.h.max(area.h));
            let gap = area.y - last.bottom();
            let max_gap = if last.w >= LONG_LINE_WIDTH {
                MAX_LONG_LINE_GAP
            } else {
                MAX_LINE_GAP
            };
            last.is_text()
                && above.target.kind != Kind::Button
                && line.kind != Kind::Button
                && last.w >= MIN_LINE_WIDTH
                && last.w >= above.target.area.w * MIN_FULL_LINE
                && above.target.outer == line.outer
                && (last.x - area.x).abs() < 4.
                && high <= low * 1.4
                && gap > -low / 2.
                && gap <= low * max_gap
                && color_diff(above.target.ink, line.ink) <= MAX_WORD_COLOR_DIFF
        });
        if let Some(above) = above {
            above.target.area.include(&area);
            above.target.kind = Kind::Paragraph;
            above.last = area;
        } else {
            joined.push(Paragraph {
                target: line,
                last: area,
            });
        }
    }
    joined.into_iter().map(|p| p.target).collect()
}

/// Decides between targets and the ones inside of them.
///
/// A button with a text is one target, even when the text isn't in its center. But when there are
/// several things inside, then the thing around them is a panel.
fn drop_nested(targets: Vec<Target>) -> Vec<Target> {
    #[derive(Default)]
    struct Inside {
        labels: usize,
        icons: usize,
    }

    let is_inside = |a: &Area, b: &Area| {
        a.w * a.h < b.w * b.h
            && a.x > b.x - 2.
            && a.y > b.y - 2.
            && a.right() < b.right() + 2.
            && a.bottom() < b.bottom() + 2.
    };
    let is_text =
        |target: &Target| (target.area.is_text() && !target.is_caret()) || target.has_icon;
    let inside: Vec<Inside> = targets
        .iter()
        .map(|outer| {
            let mut inside = Inside::default();
            for target in &targets {
                if is_inside(&target.area, &outer.area) {
                    if is_text(target) {
                        inside.labels += 1;
                    } else {
                        inside.icons += 1;
                    }
                }
            }
            inside
        })
        .collect();
    let is_panel = |idx: usize| {
        let Inside { labels, icons } = inside[idx];
        match targets[idx].kind {
            Kind::Paragraph => labels + icons > 0,
            _ => labels > 1 || (labels == 0 && icons > 1),
        }
    };

    let keep: Vec<bool> = targets
        .iter()
        .enumerate()
        .map(|(idx, target)| {
            !is_panel(idx)
                && !targets.iter().enumerate().any(|(outer_idx, outer)| {
                    if !is_inside(&target.area, &outer.area) || is_panel(outer_idx) {
                        return false;
                    }
                    if is_text(target) || inside[outer_idx].labels == 0 {
                        return true;
                    }
                    // Icons beside the only text can be separate buttons, like the one that closes
                    // a tab. But the first one, or an arrow, belongs to the text.
                    let text = targets
                        .iter()
                        .find(|text| is_text(text) && is_inside(&text.area, &outer.area));
                    text.is_some_and(|text| {
                        let is_before = target.area.x < text.area.x;
                        target.is_caret() || (is_before && !text.has_icon)
                    })
                })
        })
        .collect();
    targets
        .into_iter()
        .zip(keep)
        .filter_map(|(target, keep)| keep.then_some(target))
        .collect()
}

/// Canny edge detection.
fn edges(gray: &[u8], width: usize, height: usize) -> Vec<bool> {
    let mut gradient = vec![(0i16, 0i16); width * height];
    for y in 1..height - 1 {
        let row = |y: usize| &gray[y * width..][..width];
        let (above, this, below) = (row(y - 1), row(y), row(y + 1));
        let out = &mut gradient[y * width..][..width];
        for x in 1..width - 1 {
            let at = |row: &[u8], x: usize| i16::from(row[x]);
            let dx = at(above, x + 1) - at(above, x - 1)
                + 2 * (at(this, x + 1) - at(this, x - 1))
                + at(below, x + 1)
                - at(below, x - 1);
            let dy = at(below, x - 1) - at(above, x - 1)
                + 2 * (at(below, x) - at(above, x))
                + at(below, x + 1)
                - at(above, x + 1);
            out[x] = (dx, dy);
        }
    }
    let strength = |idx: usize| {
        let (dx, dy) = gradient[idx];
        i32::from(dx.abs()) + i32::from(dy.abs())
    };

    // Keep pixels that are the strongest across the edge.
    let mut weak = vec![false; width * height];
    let mut mask = vec![false; width * height];
    let mut queue = Vec::new();
    for y in 1..height - 1 {
        for x in 1..width - 1 {
            let idx = y * width + x;
            let s = strength(idx);
            if s <= EDGE_LOW {
                continue;
            }

            let (dx, dy) = (i32::from(gradient[idx].0), i32::from(gradient[idx].1));
            // Slopes of 22.5 and 67.5 degrees.
            let (ax, ay) = (f64::from(dx.abs()), f64::from(dy.abs()));
            let step = if ay < ax * 0.4142 {
                1
            } else if ay > ax * 2.4142 {
                width
            } else if (dx < 0) == (dy < 0) {
                width + 1
            } else {
                width - 1
            };
            if s > strength(idx - step) && s >= strength(idx + step) {
                weak[idx] = true;
                if s > EDGE_HIGH {
                    mask[idx] = true;
                    queue.push(idx);
                }
            }
        }
    }

    // Follow the edges from their strong parts.
    while let Some(idx) = queue.pop() {
        for row in [idx - width, idx, idx + width] {
            for next in row - 1..=row + 1 {
                if weak[next] && !mask[next] {
                    mask[next] = true;
                    queue.push(next);
                }
            }
        }
    }

    mask
}

/// Thickens the mask with a `kw` by `kh` rectangle.
fn dilate(mask: &mut [bool], width: usize, height: usize, kw: usize, kh: usize) {
    let mut line = vec![false; width.max(height)];
    let mut spread = |mask: &mut [bool], start: usize, step: usize, len: usize, k: usize| {
        let line = &mut line[..len];
        line.fill(false);
        for i in 0..len {
            if mask[start + i * step] {
                let from = i.saturating_sub(k / 2);
                let to = (i + k - k / 2).min(len);
                line[from..to].fill(true);
            }
        }
        for (i, value) in line.iter().enumerate() {
            mask[start + i * step] = *value;
        }
    };

    for y in 0..height {
        spread(mask, y * width, 1, width, kw);
    }
    for x in 0..width {
        spread(mask, x, width, height, kh);
    }
}

/// Outline of a connected shape, or of a hole in one.
#[derive(Debug)]
struct Shape {
    /// Index of the outline directly around this one. Always lower than its own index.
    parent: Option<usize>,
    /// Bounds in pixels, inclusive.
    min: (usize, usize),
    max: (usize, usize),
}

/// Finds outlines of all shapes and holes, outer ones first.
fn shapes(mask: &[bool], width: usize, height: usize) -> Vec<Shape> {
    const NONE: u32 = u32::MAX;

    // Pad with one pixel, so that everything outside is a single region and so is label 0.
    let (pw, ph) = (width + 2, height + 2);
    let is_set = |x: usize, y: usize| {
        (1..=width).contains(&x) && (1..=height).contains(&y) && mask[(y - 1) * width + x - 1]
    };

    // Every label points at an equal or a lower one of the same region.
    let mut links: Vec<u32> = Vec::new();
    // Region above the first pixel of each label.
    let mut above_first: Vec<u32> = Vec::new();
    let mut bounds: Vec<((usize, usize), (usize, usize))> = Vec::new();

    fn find(links: &mut [u32], mut label: u32) -> u32 {
        while links[label as usize] != label {
            let up = links[links[label as usize] as usize];
            links[label as usize] = up;
            label = up;
        }
        label
    }

    let mut prev = vec![(false, NONE); pw];
    let mut row = vec![(false, NONE); pw];
    for y in 0..ph {
        for x in 0..pw {
            let set = is_set(x, y);
            let mut label = NONE;
            let mut join = |links: &mut Vec<u32>, (other_set, other): (bool, u32)| {
                if other == NONE || other_set != set || other == label {
                    return;
                }
                if label == NONE {
                    label = find(links, other);
                    return;
                }
                let (a, b) = (find(links, label), find(links, other));
                links[a.max(b) as usize] = a.min(b);
                label = a.min(b);
            };

            if x > 0 {
                join(&mut links, row[x - 1]);
            }
            join(&mut links, prev[x]);
            // Shapes connect diagonally, holes don't.
            if set {
                if x > 0 {
                    join(&mut links, prev[x - 1]);
                }
                if x + 1 < pw {
                    join(&mut links, prev[x + 1]);
                }
            }

            if label == NONE {
                label = links.len() as u32;
                links.push(label);
                above_first.push(prev[x].1);
                bounds.push(((x, y), (x, y)));
            }
            let (min, max) = &mut bounds[label as usize];
            *min = (min.0.min(x), min.1.min(y));
            *max = (max.0.max(x), max.1.max(y));
            row[x] = (set, label);
        }
        std::mem::swap(&mut prev, &mut row);
    }

    // Labels grow in reading order, so a region keeps the label of its first pixel, and the region
    // around it has a lower one.
    for label in (0..links.len()).rev() {
        let root = find(&mut links, label as u32) as usize;
        if root != label {
            let (min, max) = bounds[label];
            let b = &mut bounds[root];
            b.0 = (b.0 .0.min(min.0), b.0 .1.min(min.1));
            b.1 = (b.1 .0.max(max.0), b.1 .1.max(max.1));
        }
    }

    let mut index = vec![None; links.len()];
    let mut shapes = Vec::new();
    // Skip the outside.
    for label in 1..links.len() {
        if links[label] as usize != label {
            continue;
        }
        let around = find(&mut links, above_first[label]) as usize;
        index[label] = Some(shapes.len());
        let (min, max) = bounds[label];
        shapes.push(Shape {
            parent: index[around],
            // Remove the padding.
            min: (min.0 - 1, min.1 - 1),
            max: (max.0 - 1, max.1 - 1),
        });
    }
    shapes
}

/// Joins the stacked bars of a menu icon.
fn join_bars(mut targets: Vec<Target>) -> Vec<Target> {
    targets.sort_by(|a, b| a.area.y.total_cmp(&b.area.y));

    // Along with the height of the last bar, or zero for everything else.
    let mut joined: Vec<(Target, f64)> = Vec::new();
    for target in targets {
        let area = target.area;
        let is_bar = area.h < MAX_LINE_HEIGHT && area.w > area.h * 2.;
        let above = joined.iter_mut().rev().find(|(above, bar_height)| {
            let above = &above.area;
            is_bar
                && *bar_height > 0.
                && (above.x - area.x).abs() < 2.
                && (above.w - area.w).abs() < 2.
                && area.y - above.bottom() < MAX_LINE_HEIGHT
        });
        if let Some((above, _)) = above {
            above.area.include(&area);
        } else {
            joined.push((target, if is_bar { area.h } else { 0. }));
        }
    }
    joined.into_iter().map(|(target, _)| target).collect()
}

/// Picks shapes that look clickable.
fn pick_targets(shapes: &[Shape], scale: f64) -> Vec<Picked> {
    let mut targets: Vec<Picked> = Vec::new();
    // Index of the innermost target at or around each shape.
    let mut around: Vec<Option<usize>> = Vec::with_capacity(shapes.len());

    for shape in shapes {
        let outer = shape.parent.and_then(|parent| around[parent]);
        let area = Area {
            x: shape.min.0 as f64 / scale,
            y: shape.min.1 as f64 / scale,
            w: (shape.max.0 - shape.min.0 + 1) as f64 / scale,
            h: (shape.max.1 - shape.min.1 + 1) as f64 / scale,
        };

        let fits = area.w > MIN_WIDTH
            && area.w < MAX_WIDTH
            && area.h > MIN_HEIGHT
            && area.h < MAX_HEIGHT
            && (area.h >= MAX_LINE_HEIGHT || area.w < MAX_BAR_WIDTH);
        let is_new = outer.map_or(true, |outer| {
            let outer = &mut targets[outer];
            // Holes of letters are never wide.
            outer.has_text |= area.is_text() && outer.area.w >= MIN_BUTTON_WIDTH;

            let outer = &outer.area;
            let ((x, y), (ox, oy)) = (area.center(), outer.center());
            // A word in the middle can still be only a part of the text.
            let is_word = area.is_text() && area.w < outer.w * 0.75;
            let same_center =
                !is_word && (x - ox).abs() < SAME_CENTER && (y - oy).abs() < SAME_CENTER;
            let in_icon = (outer.w - outer.h).abs() < 5. && outer.w < MAX_ICON;
            area.h > MIN_INNER_HEIGHT && !same_center && !in_icon
        });

        if fits && is_new {
            around.push(Some(targets.len()));
            targets.push(Picked {
                area,
                outer,
                has_text: false,
            });
        } else {
            around.push(outer);
        }
    }

    targets
}

#[cfg(test)]
mod tests {
    use super::*;

    const WIDTH: usize = 800;
    const HEIGHT: usize = 600;
    const BLACK: [u8; 3] = [0, 0, 0];
    const BLUE: [u8; 3] = [40, 80, 220];

    struct TestPicture(Vec<u8>);

    impl TestPicture {
        fn new() -> Self {
            Self(vec![255; WIDTH * HEIGHT * 4])
        }

        fn fill(&mut self, x: usize, y: usize, w: usize, h: usize, color: [u8; 3]) -> &mut Self {
            for y in y..y + h {
                for x in x..x + w {
                    self.0[(y * WIDTH + x) * 4..][..3].copy_from_slice(&color);
                }
            }
            self
        }

        fn outline(&mut self, x: usize, y: usize, w: usize, h: usize) -> &mut Self {
            self.fill(x, y, w, h, BLACK)
                .fill(x + 1, y + 1, w - 2, h - 2, [255; 3])
        }

        /// Something like a word: letters with gaps of 2 px.
        fn word(&mut self, x: usize, y: usize, letters: usize, color: [u8; 3]) -> usize {
            for i in 0..letters {
                self.fill(x + i * 8, y, 6, 12, color);
            }
            x + letters * 8 - 2
        }

        fn centers(&self) -> Vec<(i32, i32)> {
            let mut centers: Vec<_> = detect(&self.0, WIDTH, HEIGHT, 1.)
                .iter()
                .map(|area| {
                    let (x, y) = area.center();
                    (x.round() as i32, y.round() as i32)
                })
                .collect();
            centers.sort();
            centers
        }
    }

    #[track_caller]
    fn assert_near(actual: &[(i32, i32)], expected: &[(i32, i32)]) {
        assert!(
            actual.len() == expected.len()
                && actual
                    .iter()
                    .zip(expected)
                    .all(|(a, b)| (a.0 - b.0).abs() <= 2 && (a.1 - b.1).abs() <= 2),
            "{actual:?} != {expected:?}"
        );
    }

    #[test]
    fn empty_picture_has_no_targets() {
        assert_near(&TestPicture::new().centers(), &[]);
        assert!(detect(&[], 0, 0, 1.).is_empty());
        assert!(detect(&[0; 16], 2, 2, 1.).is_empty());
        assert!(detect(&[0; 16], 1920, 1080, 1.).is_empty());
    }

    #[test]
    fn button_is_one_target_with_its_text() {
        let mut p = TestPicture::new();
        p.outline(100, 100, 120, 32);
        p.word(140, 110, 5, BLACK);
        assert_near(&p.centers(), &[(160, 116)]);
    }

    #[test]
    fn buttons_in_a_big_panel_are_separate() {
        let mut p = TestPicture::new();
        p.outline(20, 20, 700, 400);
        p.outline(100, 100, 120, 32);
        p.outline(300, 100, 120, 32);
        assert_near(&p.centers(), &[(160, 116), (360, 116)]);
    }

    #[test]
    fn links_are_separate_from_the_text_around() {
        let mut p = TestPicture::new();
        let end = p.word(100, 100, 4, BLACK);
        let end = p.word(end + 5, 100, 6, BLACK);
        let link = end + 5;
        let end = p.word(link, 100, 5, BLUE);
        let end = p.word(end + 5, 100, 4, BLUE);
        p.word(end + 5, 100, 6, BLACK);
        // There's nothing to click in the text itself.
        assert_near(&p.centers(), &[(((link + end) / 2) as i32, 106)]);
    }

    #[test]
    fn menu_entries_are_separate() {
        let mut p = TestPicture::new();
        let end = p.word(100, 100, 4, BLACK);
        p.word(end + 14, 100, 4, BLACK);
        assert_eq!(p.centers().len(), 2);
    }

    #[test]
    fn menu_icon_is_one_target_and_underline_is_none() {
        let mut p = TestPicture::new();
        for i in 0..3 {
            p.fill(100, 100 + i * 7, 20, 2, BLACK);
        }
        p.fill(300, 100, 90, 2, BLACK);
        assert_near(&p.centers(), &[(110, 108)]);
    }

    #[test]
    fn icon_and_its_label_are_one_target() {
        let mut p = TestPicture::new();
        for y in [100, 140] {
            p.outline(100, y, 14, 14);
            p.word(124, y + 1, 5, BLACK);
        }
        assert_near(&p.centers(), &[(131, 107), (131, 147)]);
    }

    #[test]
    fn parts_of_a_button_are_one_target() {
        // Icon above the text.
        let mut p = TestPicture::new();
        p.outline(120, 100, 20, 20);
        p.word(107, 132, 6, BLACK);
        assert_near(&p.centers(), &[(130, 122)]);

        // Icon, title and subtitle.
        let mut p = TestPicture::new();
        p.outline(100, 100, 24, 24);
        p.word(138, 96, 8, BLACK);
        p.word(138, 114, 12, BLACK);
        assert_near(&p.centers(), &[(166, 111)]);

        // Icon, text and an arrow, with a border around them.
        let mut p = TestPicture::new();
        p.outline(100, 100, 160, 34);
        p.outline(110, 110, 14, 14);
        p.word(134, 111, 8, BLACK);
        for i in 0..5 {
            p.fill(230 + i, 114 + i, 2, 2, BLACK);
            p.fill(239 - i, 114 + i, 2, 2, BLACK);
        }
        assert_near(&p.centers(), &[(180, 117)]);

        // Icon made of two parts.
        let mut p = TestPicture::new();
        p.fill(100, 100, 18, 3, BLACK);
        p.fill(104, 107, 10, 8, BLACK);
        assert_near(&p.centers(), &[(109, 107)]);
    }

    #[test]
    fn icon_with_a_number_and_a_label() {
        let mut p = TestPicture::new();
        p.outline(100, 100, 14, 14);
        p.word(124, 101, 2, BLACK);
        // In another color, so these aren't words of one text.
        let end = p.word(146, 101, 8, [140, 140, 140]);
        assert_near(&p.centers(), &[((100 + end as i32) / 2, 107)]);
    }

    #[test]
    fn icons_side_by_side_are_separate() {
        let mut p = TestPicture::new();
        for x in [100, 124, 148] {
            p.outline(x, 100, 14, 14);
        }
        assert_near(&p.centers(), &[(107, 107), (131, 107), (155, 107)]);
    }

    #[test]
    fn dash_is_a_part_of_the_line() {
        let mut p = TestPicture::new();
        let end = p.word(100, 100, 6, BLACK);
        p.fill(end + 5, 105, 6, 2, BLACK);
        let end = p.word(end + 16, 100, 6, BLACK);
        // Lone ones are nothing.
        p.fill(400, 105, 6, 2, BLACK);
        p.fill(500, 103, 5, 5, BLACK);
        assert_near(&p.centers(), &[((100 + end as i32) / 2, 106)]);
    }

    #[test]
    fn paragraph_is_one_target_but_a_list_is_not() {
        let mut p = TestPicture::new();
        for (i, letters) in [30, 28, 10].into_iter().enumerate() {
            p.word(100, 100 + i * 17, letters, BLACK);
        }
        for i in 0..3 {
            p.word(500, 100 + i * 24, 20, BLACK);
        }
        let centers = p.centers();
        assert_near(&centers[..1], &[(219, 123)]);
        assert_near(&centers[1..], &[(579, 106), (579, 130), (579, 154)]);
    }

    #[test]
    fn button_with_an_icon_beside_its_text() {
        let mut p = TestPicture::new();
        // A tab with a button that closes it.
        p.outline(100, 100, 200, 34);
        p.word(120, 111, 8, BLACK);
        p.outline(270, 110, 14, 14);
        assert_near(&p.centers(), &[(200, 117), (277, 117)]);
    }

    #[test]
    fn photo_has_no_targets() {
        let mut p = TestPicture::new();
        // Pseudorandom blocks.
        let mut seed = 1u32;
        for y in (0..HEIGHT).step_by(3) {
            for x in (0..WIDTH).step_by(3) {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                p.fill(x, y, 3.min(WIDTH - x), 3, [(seed >> 24) as u8; 3]);
            }
        }
        let count = p.centers().len();
        assert!(count < 10, "{count}");
    }

    #[test]
    fn coordinates_are_logical() {
        let mut p = TestPicture::new();
        p.outline(200, 200, 240, 64);
        let areas = detect(&p.0, WIDTH, HEIGHT, 2.);
        assert_eq!(areas.len(), 1);
        let (x, y) = areas[0].center();
        assert!((x - 160.).abs() <= 2. && (y - 116.).abs() <= 2.);
    }
}

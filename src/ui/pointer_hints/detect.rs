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
const MIN_HEIGHT: f64 = 3.;

/// Shapes inside of a target that are flatter than this are lines of an icon.
const MIN_INNER_HEIGHT: f64 = 6.;
/// Shapes centered this close to the target around them lead to the same click.
const SAME_CENTER: f64 = 8.;
/// Square targets up to this size are icon buttons, their contents are a picture.
const MAX_ICON: f64 = 40.;

/// Shapes flatter than this are lines: bars of a menu icon, or underlines when they are long.
const MAX_LINE_HEIGHT: f64 = 7.;
const MAX_BAR_WIDTH: f64 = 40.;
/// Widest gap between words of one line, relative to its height.
const MAX_WORD_GAP: f64 = 0.35;
/// Biggest difference between colors of words that belong together, out of 765.
const MAX_WORD_COLOR_DIFF: i32 = 120;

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
    dilate(&mut mask, width, height, reach(3.5), reach(2.5));

    let targets = pick_targets(&shapes(&mask, width, height), scale);
    let targets = targets
        .into_iter()
        .map(|(area, outer)| Word {
            area,
            outer,
            ink: ink_color(pixels, width, height, scale, &area),
        })
        .collect();
    join_bars(join_words(targets))
}

struct Word {
    area: Area,
    outer: Option<usize>,
    ink: [i32; 3],
}

fn color_diff(a: [i32; 3], b: [i32; 3]) -> i32 {
    a.iter().zip(b).map(|(a, b)| (a - b).abs()).sum()
}

/// Color that stands out the most from the background of an area, the text color for words.
fn ink_color(pixels: &[u8], width: usize, height: usize, scale: f64, area: &Area) -> [i32; 3] {
    let x0 = ((area.x * scale) as usize).min(width - 1);
    let y0 = ((area.y * scale) as usize).min(height - 1);
    let x1 = (((area.x + area.w) * scale) as usize).clamp(x0 + 1, width);
    let y1 = (((area.y + area.h) * scale) as usize).clamp(y0 + 1, height);

    let at = |x: usize, y: usize| {
        let p = &pixels[(y * width + x) * 4..];
        [i32::from(p[0]), i32::from(p[1]), i32::from(p[2])]
    };
    // The first pixel is outside of the shape, since shapes are thickened.
    let background = at(x0, y0);
    (y0..y1)
        .flat_map(|y| (x0..x1).map(move |x| at(x, y)))
        .max_by_key(|color| color_diff(*color, background))
        .unwrap_or(background)
}

/// Joins words of the same color that follow each other on a line, like in "Pull requests". Links
/// inside of a text have their own color, so they remain separate.
fn join_words(mut words: Vec<Word>) -> Vec<Area> {
    words.sort_by(|a, b| a.area.x.total_cmp(&b.area.x));

    let mut lines: Vec<Word> = Vec::new();
    for word in words {
        let (area, height) = (word.area, word.area.h);
        let line = lines.iter_mut().rev().find(|line| {
            let l = &line.area;
            let gap = area.x - (l.x + l.w);
            let overlap = (l.y + l.h).min(area.y + area.h) - l.y.max(area.y);
            // Not when one is inside of the other.
            line.outer == word.outer
                && gap > -MIN_WIDTH
                && gap <= l.h.min(height) * MAX_WORD_GAP
                && overlap >= l.h.min(height) * 0.6
                && l.h.max(height) <= l.h.min(height) * 2.
                && color_diff(line.ink, word.ink) <= MAX_WORD_COLOR_DIFF
        });

        if let Some(line) = line {
            let l = &mut line.area;
            let (right, bottom) = (
                (l.x + l.w).max(area.x + area.w),
                (l.y + l.h).max(area.y + area.h),
            );
            l.y = l.y.min(area.y);
            l.w = right - l.x;
            l.h = bottom - l.y;
        } else {
            lines.push(word);
        }
    }

    lines.into_iter().map(|line| line.area).collect()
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
fn join_bars(mut areas: Vec<Area>) -> Vec<Area> {
    areas.sort_by(|a, b| a.y.total_cmp(&b.y));

    let mut joined: Vec<(Area, f64)> = Vec::new();
    for area in areas {
        let is_bar = area.h < MAX_LINE_HEIGHT && area.w > area.h * 2.;
        let above = joined.iter_mut().rev().find(|(above, bar_height)| {
            is_bar
                && *bar_height > 0.
                && (above.x - area.x).abs() < 2.
                && (above.w - area.w).abs() < 2.
                && area.y - (above.y + above.h) < MAX_LINE_HEIGHT
        });
        if let Some((above, _)) = above {
            above.h = area.y + area.h - above.y;
        } else {
            joined.push((area, if is_bar { area.h } else { 0. }));
        }
    }
    joined.into_iter().map(|(area, _)| area).collect()
}

/// Picks shapes that look clickable, along with the index of the target around each.
fn pick_targets(shapes: &[Shape], scale: f64) -> Vec<(Area, Option<usize>)> {
    let mut targets: Vec<(Area, Option<usize>)> = Vec::new();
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
            let outer = &targets[outer].0;
            let ((x, y), (ox, oy)) = (area.center(), outer.center());
            let same_center = (x - ox).abs() < SAME_CENTER && (y - oy).abs() < SAME_CENTER;
            let in_icon = (outer.w - outer.h).abs() < 5. && outer.w < MAX_ICON;
            area.h > MIN_INNER_HEIGHT && !same_center && !in_icon
        });

        if fits && is_new {
            around.push(Some(targets.len()));
            targets.push((area, outer));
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

    struct Picture(Vec<u8>);

    impl Picture {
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
        assert_near(&Picture::new().centers(), &[]);
        assert!(detect(&[], 0, 0, 1.).is_empty());
        assert!(detect(&[0; 16], 2, 2, 1.).is_empty());
        assert!(detect(&[0; 16], 1920, 1080, 1.).is_empty());
    }

    #[test]
    fn button_is_one_target_with_its_text() {
        let mut p = Picture::new();
        p.outline(100, 100, 120, 32);
        p.word(140, 110, 5, BLACK);
        assert_near(&p.centers(), &[(160, 116)]);
    }

    #[test]
    fn buttons_in_a_big_panel_are_separate() {
        let mut p = Picture::new();
        p.outline(20, 20, 700, 400);
        p.outline(100, 100, 120, 32);
        p.outline(300, 100, 120, 32);
        assert_near(&p.centers(), &[(160, 116), (360, 116)]);
    }

    #[test]
    fn links_are_separate_from_the_text_around() {
        let mut p = Picture::new();
        let end = p.word(100, 100, 4, BLACK);
        let end = p.word(end + 5, 100, 6, BLACK);
        let link = end + 5;
        let end = p.word(link, 100, 5, BLUE);
        let end = p.word(end + 5, 100, 4, BLUE);
        let text = (100 + link - 5) / 2;
        assert_near(
            &p.centers(),
            &[(text as i32, 106), (((link + end) / 2) as i32, 106)],
        );
    }

    #[test]
    fn menu_entries_are_separate() {
        let mut p = Picture::new();
        let end = p.word(100, 100, 4, BLACK);
        p.word(end + 14, 100, 4, BLACK);
        assert_eq!(p.centers().len(), 2);
    }

    #[test]
    fn menu_icon_is_one_target_and_underline_is_none() {
        let mut p = Picture::new();
        for i in 0..3 {
            p.fill(100, 100 + i * 7, 20, 2, BLACK);
        }
        p.fill(300, 100, 90, 2, BLACK);
        assert_near(&p.centers(), &[(110, 108)]);
    }

    #[test]
    fn coordinates_are_logical() {
        let mut p = Picture::new();
        p.outline(200, 200, 240, 64);
        let areas = detect(&p.0, WIDTH, HEIGHT, 2.);
        assert_eq!(areas.len(), 1);
        let (x, y) = areas[0].center();
        assert!((x - 160.).abs() <= 2. && (y - 116.).abs() <= 2.);
    }
}

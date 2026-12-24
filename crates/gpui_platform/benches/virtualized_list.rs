//! Dense rows in a virtualized list, as in a monitoring dashboard: a wide table of
//! short text cells, and a wall of small rounded and bordered badges.
//! `dashboard_table` covers a table that isn't virtualized.
//! Run with `--features bench-support`.

use std::{borrow::Cow, fmt, ops::Range, time::Duration};

use gpui::{
    AnyElement, App, BenchAppContext, Context, Div, Hsla, InteractiveElement as _, IntoElement,
    Modifiers, MouseMoveEvent, ParentElement as _, PlatformInput, Render, ScrollDelta, ScrollEvent,
    SharedString, StatefulInteractiveElement as _, Styled as _, UniformListScrollHandle, Window,
    div, point, prelude::FluentBuilder as _, px, rgb, size, uniform_list,
};

const WINDOW_WIDTH: f32 = 1360.;
const WINDOW_HEIGHT: f32 = 820.;
const ROW_HEIGHT: f32 = 26.;
const ROWS: usize = 30_000;
const BADGES_PER_ROW: usize = 24;
const COLUMN_WIDTHS: [f32; 7] = [185., 125., 120., 95., 75., 90., 65.];
const STATUS_COLORS: [u32; 4] = [0x1a7f37, 0xbf8700, 0xcf222e, 0x6e7781];
const HOVERED: u32 = 0xeaeef2;

static FONT: &[u8] = include_bytes!("../../../assets/fonts/ibm-plex-sans/IBMPlexSans-Regular.ttf");

#[derive(Clone, Copy)]
enum Layout {
    Table,
    Badges,
}

struct Row {
    cells: [SharedString; COLUMN_WIDTHS.len()],
    status: SharedString,
}

struct List {
    layout: Layout,
    rows: Vec<Row>,
    selected: Option<usize>,
    scroll_handle: UniformListScrollHandle,
}

impl List {
    fn new(layout: Layout) -> Self {
        let statuses = ["Ready", "Starting", "Out of service", "Unknown"];
        let rows = (0..ROWS)
            .map(|index| Row {
                cells: [
                    format!("host-{index:05}").into(),
                    format!("region-{:02}", index % 37).into(),
                    format!("cluster-{:03}", index / 40).into(),
                    ["Contoso", "Fabrikam", "Northwind"][index % 3].into(),
                    ["East", "West"][index % 2].into(),
                    format!("zone {}", index % 9).into(),
                    (index % 17).to_string().into(),
                ],
                status: format!(
                    "{} since {:02}:{:02}",
                    statuses[index % 4],
                    index % 24,
                    index % 60
                )
                .into(),
            })
            .collect();
        Self {
            layout,
            rows,
            selected: None,
            scroll_handle: UniformListScrollHandle::new(),
        }
    }

    fn table_row(&self, index: usize, cx: &mut Context<Self>) -> AnyElement {
        let row = &self.rows[index];
        let selected = self.selected == Some(index);
        columns()
            .id(("row", index))
            .cursor_pointer()
            .when(selected, |this| this.bg(rgb(0xddf4ff)))
            .when(!selected, |this| this.hover(|style| style.bg(rgb(HOVERED))))
            .children(
                row.cells
                    .iter()
                    .zip(COLUMN_WIDTHS)
                    .map(|(text, width)| cell(width).child(text.clone())),
            )
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex_none()
                            .size(px(9.))
                            .rounded_full()
                            .bg(rgb(STATUS_COLORS[index % STATUS_COLORS.len()])),
                    )
                    .child(div().truncate().child(row.status.clone())),
            )
            .on_click(cx.listener(move |list, _, _, cx| {
                list.selected = Some(index);
                cx.notify();
            }))
            .into_any_element()
    }

    fn badge_row(&self, index: usize, cx: &mut Context<Self>) -> AnyElement {
        columns()
            .child(cell(COLUMN_WIDTHS[0]).child(self.rows[index].cells[0].clone()))
            .children((0..BADGES_PER_ROW).map(|badge| {
                let id = index * BADGES_PER_ROW + badge;
                let status = (index + badge * badge) % STATUS_COLORS.len();
                div()
                    .id(("badge", id))
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .size(px(22.))
                    .rounded_sm()
                    .border_2()
                    .border_color(rgb(0xffffff))
                    .bg(rgb(STATUS_COLORS[status]))
                    .text_size(px(11.))
                    .text_color(rgb(0xffffff))
                    .when(id.is_multiple_of(5), |this| this.opacity(0.35))
                    .cursor_pointer()
                    .child(["R", "S", "O", "?"][status])
                    .on_click(cx.listener(move |list, _, _, cx| {
                        list.selected = Some(index);
                        cx.notify();
                    }))
            }))
            .into_any_element()
    }
}

fn columns() -> Div {
    div()
        .flex()
        .items_center()
        .w_full()
        .h(px(ROW_HEIGHT))
        .pl_2()
}

fn cell(width: f32) -> Div {
    div().flex_none().w(px(width)).pr_2().truncate()
}

impl Render for List {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .bg(rgb(0xffffff))
            .font_family("IBM Plex Sans")
            .text_size(px(12.))
            .text_color(rgb(0x1f2328))
            .child(
                uniform_list(
                    "rows",
                    self.rows.len(),
                    cx.processor(|list, range: Range<usize>, _, cx| {
                        range
                            .map(|index| match list.layout {
                                Layout::Table => list.table_row(index, cx),
                                Layout::Badges => list.badge_row(index, cx),
                            })
                            .collect()
                    }),
                )
                .size_full()
                .track_scroll(&self.scroll_handle),
            )
    }
}

#[derive(Clone, Copy)]
enum Scenario {
    Refresh(Layout),
    Scroll(Layout),
    /// Only table rows have a hover style.
    HoverTable,
}

impl Scenario {
    const ALL: [Self; 5] = [
        Self::Refresh(Layout::Table),
        Self::Scroll(Layout::Table),
        Self::HoverTable,
        Self::Refresh(Layout::Badges),
        Self::Scroll(Layout::Badges),
    ];

    fn layout(self) -> Layout {
        match self {
            Self::Refresh(layout) | Self::Scroll(layout) => layout,
            Self::HoverTable => Layout::Table,
        }
    }
}

impl fmt::Display for Scenario {
    fn fmt(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        let action = match self {
            Self::Refresh(_) => "refresh",
            Self::Scroll(_) => "scroll",
            Self::HoverTable => "hover",
        };
        let layout = match self.layout() {
            Layout::Table => "table",
            Layout::Badges => "badges",
        };
        write!(formatter, "{layout}-{action}")
    }
}

fn row_center(row: usize) -> gpui::Point<gpui::Pixels> {
    point(px(400.), px(ROW_HEIGHT * (row as f32 + 0.5)))
}

#[gpui::bench(inputs = Scenario::ALL, input_name = "frame", group = "VirtualizedList", fps = 144)]
fn virtualized_list(scenario: &Scenario, cx: &mut BenchAppContext) {
    let scenario = *scenario;
    cx.update(|cx: &mut App| cx.text_system().add_fonts(vec![Cow::Borrowed(FONT)]))
        .expect("failed to load the font");

    let mut window = cx.add_empty_window();
    window.simulate_resize(size(px(WINDOW_WIDTH), px(WINDOW_HEIGHT)));
    let list =
        window.update(|window, cx| window.replace_root(cx, |_, _| List::new(scenario.layout())));
    cx.run_until_idle();

    let visible_rows = (WINDOW_HEIGHT / ROW_HEIGHT) as u64;
    window.update(|window, _| {
        let scene = window.rendered_scene();
        scene.report_scene_stats(format_args!("virtualized-list/{scenario}"));
        let counts = scene.primitive_counts();
        let glyphs = counts.monochrome_sprites + counts.subpixel_sprites;
        assert!(
            glyphs as u64 > visible_rows * 8,
            "{scenario}: only {glyphs} glyphs were painted; real platform text system required"
        );
        assert!(counts.quads as u64 >= visible_rows);
    });

    let mut step = 0usize;
    cx.bench_renderer(list.clone(), |_, window, cx| {
        step += 1;
        match scenario {
            Scenario::Refresh(_) => cx.notify(),
            Scenario::HoverTable => {
                window.dispatch_event(
                    PlatformInput::MouseMove(MouseMoveEvent {
                        position: row_center(2 + step % 2),
                        pressed_button: None,
                        modifiers: Modifiers::default(),
                    }),
                    cx,
                );
            }
            Scenario::Scroll(_) => {
                // A wheel notch shows three rows that weren't in the last frame.
                let turn_after = ROWS / 4;
                let direction = if (step / turn_after).is_multiple_of(2) {
                    -1.
                } else {
                    1.
                };
                window.dispatch_event(
                    PlatformInput::Scroll(ScrollEvent {
                        position: row_center(8),
                        delta: ScrollDelta::Pixels(point(px(0.), px(direction * 3. * ROW_HEIGHT))),
                        modifiers: Modifiers::default(),
                        touch_phase: Default::default(),
                        source: Default::default(),
                    }),
                    cx,
                );
            }
        }
    });
    assert!(step > 0);

    // The last frame must match what rendering the same state from scratch paints, so
    // that a frame that skipped rendering can't pass with stale output.
    let snapshot = |window: &mut Window| {
        let scene = window.rendered_scene();
        format!(
            "{:?}\n{:?}\n{:?}",
            scene.quads, scene.monochrome_sprites, scene.subpixel_sprites
        )
    };
    let drawn = window.update(|window, _| snapshot(window));
    window.update(|window, _| window.refresh());
    cx.run_until_idle();
    let rendered = window.update(|window, _| snapshot(window));
    assert!(
        drawn == rendered,
        "{scenario}: the last frame differs from a full render"
    );

    match scenario {
        Scenario::Refresh(_) => {}
        Scenario::HoverTable => {
            let hovered = gpui::Background::from(Hsla::from(rgb(HOVERED)));
            assert!(
                window.update(|window, _| {
                    let quads = &window.rendered_scene().quads;
                    quads.iter().any(|quad| quad.background == hovered)
                }),
                "no hovered row was painted"
            );
        }
        Scenario::Scroll(_) => {
            let offset = window.update(|_, cx| {
                let handle = list.read(cx).scroll_handle.0.borrow();
                handle.base_handle.offset().y
            });
            assert!(offset < px(0.), "{scenario}: the list didn't scroll");
        }
    }
}

gpui::bench_group! {
    name = benches;
    config = criterion::Criterion::default()
        .sample_size(10)
        .warm_up_time(Duration::from_millis(500))
        .measurement_time(Duration::from_secs(2))
        .without_plots();
    targets = virtualized_list
}
gpui::bench_main!(benches);

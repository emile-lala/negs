//! The source, destination and file handling column scroll independently
//! of the photographs. Rename reuses just the naming controls.
use super::*;
use crate::widgets::text_input::{TextInputOutcome, TextInputStyle, render_text_input};
use negs_app::transfer::Extension;
use negs_library::Flag;

pub(super) fn fields(card: &mut ImportCard, cx: &mut Context<NegsApp>) {
    let opt = &card.options;
    card.fields = [opt.template.clone(), opt.custom.clone(), opt.start.to_string(), opt.digits.to_string()]
        .into_iter()
        .map(|s| InlineTextState::new(cx.focus_handle(), s))
        .collect();
}

pub(super) fn mode(card: &ImportCard, app: &NegsApp, window: &Window, cx: &mut Context<NegsApp>) -> impl IntoElement + use<> {
    let t = &app.theme;
    let mut row = div().flex().items_center().gap(px(GUTTER));
    // A camera's photographs have no folder on this computer to stay in.
    for (copy, label) in [(false, "Add"), (true, "Copy")].into_iter().filter(|(copy, _)| *copy || !card.from_camera) {
        let active = card.copies() == copy;
        row = row.child(
            div()
                .id(label)
                .cursor_pointer()
                .child(crate::widgets::controls::render_row_value(
                    label,
                    t.serif_spec(scale::VALUE, 400., false),
                    if active { t.paper } else { t.dim },
                    active,
                    t,
                    window,
                ))
                .on_click(cx.listener(move |app, _, _, cx| {
                    if let Some(card) = &mut app.library_view.card {
                        card.options.copy = copy;
                        card.update_sequence();
                        cx.notify();
                    }
                })),
        );
    }
    row
}

fn destination(cx: &mut Context<NegsApp>) {
    let receiver = cx.prompt_for_paths(PathPromptOptions { files: false, directories: true, multiple: false, prompt: Some("Copy here".into()) });
    cx.spawn(async move |this, cx| {
        if let Ok(Ok(Some(paths))) = receiver.await
            && let Some(path) = paths.into_iter().next()
        {
            let _ = this.update(cx, |app, cx| {
                if let Some(card) = &mut app.library_view.card {
                    card.options.destination = Some(path);
                    cx.notify();
                }
            });
        }
    })
    .detach();
}

fn field(card: &ImportCard, i: usize, width: f32, app: &NegsApp, window: &Window, cx: &mut Context<NegsApp>) -> AnyElement {
    let style = TextInputStyle { width, height: ROW_HEIGHT, font_size: scale::ROW_LABEL, ..Default::default() };
    render_text_input(
        format!("import-field-{i}"),
        &card.fields[i],
        style,
        &app.theme,
        window,
        cx,
        move |app, e, w, cx| {
            let Some(card) = &mut app.library_view.card else { return };
            let field = &mut card.fields[i];
            let result = field.handle_key_event(e, cx);
            if matches!(result, TextInputOutcome::Commit(_) | TextInputOutcome::Cancel) {
                app.focus_handle.focus(w, cx);
            }
            let text = field.text();
            match i {
                0 => card.options.template = text.to_owned(),
                1 => card.options.custom = text.to_owned(),
                2 => card.options.start = text.parse().unwrap_or(1),
                _ => card.options.digits = text.parse::<usize>().unwrap_or(4).clamp(1, 9),
            }
            cx.notify();
        },
        move |app: &mut NegsApp| app.library_view.card.as_mut().map(|card| &mut card.fields[i]),
    )
    .into_any_element()
}

/// Every camera that is plugged in and on, under the name it gives itself.
fn cameras(card: &ImportCard, app: &NegsApp, cx: &Context<NegsApp>) -> AnyElement {
    let t = &app.theme;
    let connected = camera::connected();
    if connected.is_empty() {
        return div().text_color(t.dim).child("None found. Plug one in with its USB cable and turn it on.").into_any_element();
    }
    let mut list = div().flex().flex_col().gap(px(GAP / 2.));
    for camera in connected {
        let chosen = card.camera_id == Some(camera.id);
        list = list.child(
            div()
                .id(("camera", camera.id))
                .flex()
                .items_center()
                .h(px(ROW_HEIGHT))
                .px(px(LIST_PAD))
                .rounded(px(TILE_RADIUS))
                .cursor_pointer()
                .text_color(if chosen { t.paper } else { t.label })
                .when(chosen, |d| d.bg(t.subtle_active))
                .when(!chosen, |d| d.hover(|s| s.bg(t.subtle_hover)))
                .child(div().flex_1().min_w_0().truncate().child(camera.name.clone()))
                .when(chosen && card.camera.is_some(), |d| d.child(div().text_color(t.dim).child(card.photos.len().to_string())))
                .on_click(cx.listener(move |app, _, _, cx| choose_camera(app, &camera, cx))),
        );
    }
    list.into_any_element()
}

/// What a name's template can say.
const TOKENS: &str = "{name}  original name
{date}  2026-11-15
{YYYY} {MM} {DD}  year, month, day
{hh} {mm} {ss}  hour, minute, second
{seq}  number, from Start
{text}  what Text says";

/// The side of the mark beside File Naming.
const MARK: f32 = 14.;

/// An "i" that lists the tokens under the pointer.
fn tokens_mark(t: &crate::theme_gpui::GpuiTheme) -> impl IntoElement + use<> {
    let (font, size) = t.serif_spec(scale::ROW_LABEL, 400., true);
    div()
        .id("name-tokens")
        .size(px(MARK))
        .flex()
        .items_center()
        .justify_center()
        .rounded_full()
        .border_1()
        .border_color(t.dim)
        .text_color(t.label)
        .font(font)
        .text_size(px(size))
        .line_height(px(MARK))
        .hover(|el| el.border_color(t.paper).text_color(t.paper))
        .tooltip(crate::tooltip::tip(TOKENS, t))
        .child("i")
}

pub(super) fn panel(app: &NegsApp, card: &ImportCard, window: &Window, cx: &mut Context<NegsApp>) -> impl IntoElement + use<> {
    let t = &app.theme;
    let opt = &card.options;
    let section = |label: &str| div().pt(px(GAP)).child(tracked_section_title(label.into(), false, t, window));
    let row = || div().flex().items_center().justify_between().gap(px(GAP));
    let mut column = div().id("import-options").w(px(SOURCE_WIDTH)).min_h_0().overflow_y_scroll().flex_shrink_0().border_r_1().border_color(t.line);
    let mut body = div().p(px(GUTTER * 0.7)).flex().flex_col().gap(px(GUTTER / 2.));
    if !card.rename {
        body = body
            .child(section("Folders and Files"))
            .child(render_outlined_button("choose-folders", "Choose Folders…", true, None, t, cx, |_, _, cx| choose(true, cx)))
            .child(render_outlined_button("choose-files", "Choose Files…", true, None, t, cx, |_, _, cx| choose(false, cx)));
        if let Some(path) = card.sources.first().filter(|_| !card.from_camera) {
            let rest = card.sources.len() - 1;
            let label = if rest == 0 { negs_app::model::file_name(path) } else { format!("{} sources", rest + 1) };
            body = body.child(div().id("import-sources").truncate().tooltip(crate::tooltip::tip(path.display().to_string(), t)).child(label));
        }
        let tick = |id: &'static str, label: &'static str, value: bool| {
            row().child(label).child(render_tick_box(id.into(), value, true, t, cx, move |app, on, _, cx| {
                if let Some(card) = &mut app.library_view.card {
                    if id == "import-recursive" {
                        card.options.recursive = on;
                    } else {
                        card.options.skip_duplicates = on;
                    }
                    // A camera still opening is read with this once it has.
                    if !card.from_camera || card.camera.is_some() {
                        scan(app, cx);
                    }
                    cx.notify();
                }
            }))
        };
        if !card.from_camera {
            body = body.child(tick("import-recursive", "Include subfolders", opt.recursive));
        }
        if camera::LISTED {
            body = body.child(section("Cameras")).child(cameras(card, app, cx));
        }
        body = body.child(section("Duplicates")).child(tick("skip-duplicates", "Skip likely duplicates", opt.skip_duplicates));
        if !card.photos.is_empty() {
            body = body.child(div().text_color(t.dim).child(format!("{} duplicates skipped", card.photos.len() - card.new_count)));
        }
        if !card.copies() {
            body = body.child(div().text_color(t.dim).child("Keep originals in their current folders."));
        } else {
            if card.from_camera {
                body = body.child(div().text_color(t.dim).child("Nothing on the camera is changed."));
            }
            body = body
                .child(section("Destination"))
                .child(render_outlined_button("destination", "Choose Destination…", true, None, t, cx, |_, _, cx| destination(cx)));
            if let Some(path) = &opt.destination {
                body = body
                    .child(div().id("copy-to").truncate().tooltip(crate::tooltip::tip(path.display().to_string(), t)).child(negs_app::model::file_name(path)));
            }
            body = body.child(row().child("Organize by date").child(render_tick_box("by-date".into(), opt.by_date, true, t, cx, |app, on, _, cx| {
                if let Some(card) = &mut app.library_view.card {
                    card.options.by_date = on;
                    cx.notify();
                }
            })));
        }
    }
    if card.rename || card.copies() {
        let width = SOURCE_WIDTH - GUTTER * 1.5;
        let case = match opt.extension {
            Extension::Original => "Original",
            Extension::Lower => "lower",
            Extension::Upper => "UPPER",
        };
        body = body
            .child(row().child(div().flex().items_end().gap(px(GAP)).child(section("File Naming")).child(tokens_mark(t))).child(render_word_button(
                "cycle-template",
                "Next",
                scale::WORD_BUTTON,
                !opt.templates.is_empty(),
                Some("Next saved template".into()),
                t,
                cx,
                |app, _, cx| {
                    let Some(card) = &mut app.library_view.card else { return };
                    let options = &mut card.options;
                    let index = options.templates.iter().position(|s| s == &options.template).map_or(0, |i| (i + 1) % options.templates.len());
                    if let Some(template) = options.templates.get(index) {
                        options.template.clone_from(template);
                        card.fields[0].sync_external(template.clone());
                        cx.notify();
                    }
                },
            )))
            .child(field(card, 0, width, app, window, cx))
            .child(row().child("Text").child(field(card, 1, width * 0.72, app, window, cx)))
            .child(row().child("Start").child(field(card, 2, width * 0.29, app, window, cx)).child("Digits").child(field(
                card,
                3,
                width * 0.20,
                app,
                window,
                cx,
            )))
            .child(row().child("Extension").child(render_word_button("extension", case, scale::WORD_BUTTON, true, None, t, cx, |app, _, cx| {
                if let Some(card) = &mut app.library_view.card {
                    card.options.extension = match card.options.extension {
                        Extension::Original => Extension::Lower,
                        Extension::Lower => Extension::Upper,
                        Extension::Upper => Extension::Original,
                    };
                    cx.notify();
                }
            })));
        if let Some(p) = card.photos.get(card.cursor)
            && let Some((n, raw)) = card.sequence.get(&p.path)
        {
            let date = card.dates.get(&card.cursor).copied().flatten();
            let name = opt.filename(raw, date, *n, 0, &p.path).unwrap_or_else(|e| e.to_string());
            body = body.child(div().id("name-preview").text_color(t.paper).tooltip(crate::tooltip::tip(name.clone(), t)).truncate().child(name));
        }
    }
    if !card.rename && app.model.prefs.library.sidecars() {
        let rating = card.apply.rating.map_or("Keep".into(), |v| format!("{v} of 5"));
        let flag = match card.apply.flag {
            None => "Keep",
            Some(Flag::Pick) => "Pick",
            Some(Flag::Reject) => "Reject",
        };
        let preset = app.model.presets.iter().find(|p| Some(&p.path) == card.apply.preset.as_ref()).map_or("None".into(), |p| p.name());
        body = body.child(section("Apply During Import"));
        for (id, label, value) in [("rating", "Rating", rating), ("flag", "Flag", flag.to_owned()), ("preset", "Preset", preset)] {
            body = body.child(row().child(label).child(div().min_w_0().truncate().child(render_word_button(
                format!("apply-{id}"),
                value,
                scale::WORD_BUTTON,
                true,
                None,
                t,
                cx,
                move |app, _, cx| {
                    let Some(card) = &mut app.library_view.card else { return };
                    let apply = &mut card.apply;
                    match id {
                        "rating" => {
                            apply.rating = match apply.rating {
                                Some(5) => None,
                                n => Some(n.unwrap_or(0) + 1),
                            }
                        }
                        "flag" => {
                            apply.flag = match apply.flag {
                                None => Some(Flag::Pick),
                                Some(Flag::Pick) => Some(Flag::Reject),
                                _ => None,
                            }
                        }
                        _ => {
                            let presets = &app.model.presets;
                            let i = presets.iter().position(|p| Some(&p.path) == apply.preset.as_ref()).map_or(0, |i| i + 1);
                            apply.preset = presets.get(i).map(|p| p.path.clone());
                        }
                    }
                    cx.notify();
                },
            ))));
        }
    }
    column = column.child(body);
    column
}

//! Throwaway spike for robos: chat, diff and line comments from one GPUI view,
//! run natively and in the browser. Answers are simulated.
use std::{borrow::Cow, rc::Rc, time::Duration};

use gpui_kit::component::{
    ActiveTheme as _, Selectable as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    diff::{Diff, DiffAnnotation, DiffFile, DiffLinePosition, DiffLineRange, DiffMode, DiffState},
    h_flex,
    input::{InputEvent, Textarea, TextareaState},
    text::{TextView, TextViewState},
    theme::Theme,
    v_flex,
};
use gpui_kit::{prelude::*, *};

gpui_kit::assets::icon_assets!(pub Icons, [Plus, ChevronDown, ChevronRight, ChevronUp, ChevronsUpDown, Check, Copy, X, Minus, Ellipsis]);

const SAMPLE: &str = include_str!("../data/sample.diff");
const HISTORY: usize = 300;
const NARROW: f32 = 760.;

struct Message {
    user: bool,
    text: Entity<TextViewState>,
}

struct Comment {
    id: ElementId,
    range: DiffLineRange,
    body: SharedString,
}

pub struct Hub {
    messages: Vec<Message>,
    list: ListState,
    input: Entity<TextareaState>,
    diff: Entity<DiffState>,
    comments: Vec<Comment>,
    draft: Option<(DiffLineRange, Entity<TextareaState>)>,
    show_diff: bool,
    large: bool,
    reply: Task<()>,
    _subs: Vec<Subscription>,
}

fn files(large: bool) -> Vec<DiffFile> {
    let mut patch = String::from(SAMPLE);
    if large {
        patch.push_str("diff --git a/big.py b/big.py\n--- a/big.py\n+++ b/big.py\n@@ -1,20000 +1,20000 @@\n");
        for n in 1..=20000 {
            if n % 10 == 0 {
                patch.push_str(&format!("-value_{n} = compute({n})\n+value_{n} = compute({n}, retry=True)\n"));
            } else {
                patch.push_str(&format!(" value_{n} = compute({n})\n"));
            }
        }
    }
    DiffFile::parse(&patch).expect("sample diff parses")
}

fn describe(range: &DiffLineRange) -> String {
    let (a, b) = (range.start().min(range.end()), range.start().max(range.end()));
    let lines = if a == b { format!("{a}") } else { format!("{a}-{b}") };
    format!("{}:{lines}", range.path())
}

impl Hub {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(1, 6)
                .submit_on_enter(true)
                .placeholder("Nachricht an die KI")
        });
        let diff = cx.new(|cx| DiffState::new(files(false), cx));
        let subs = vec![
            cx.observe(&diff, |_, _, cx| cx.notify()),
            cx.subscribe_in(&input, window, |this, _, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::PressEnter { shift: false, .. }) {
                    this.send(window, cx);
                }
            }),
        ];
        let mut this = Self {
            messages: vec![],
            list: ListState::new(0, ListAlignment::Bottom, px(400.)),
            input,
            diff,
            comments: vec![],
            draft: None,
            show_diff: false,
            large: false,
            reply: Task::ready(()),
            _subs: subs,
        };
        for n in 0..HISTORY {
            let text = if n % 2 == 0 {
                format!("Frage {}: Warum schlägt der Test für `textwrap` fehl?", n / 2 + 1)
            } else {
                format!("**Antwort {}:** Die Einrückung geht verloren. Größe prüfen:\n\n- Ursache in `_wrap_chunks`\n- Fix ist eine Zeile\n\n```python\nif self.drop_whitespace and lines:\n    del chunks[-1]\n```", n / 2 + 1)
            };
            this.push(n % 2 == 0, text, cx);
        }
        this
    }

    fn push(&mut self, user: bool, text: String, cx: &mut Context<Self>) -> Entity<TextViewState> {
        let text = cx.new(|cx| TextViewState::markdown(&text, cx));
        self.messages.push(Message { user, text: text.clone() });
        let ix = self.messages.len() - 1;
        self.list.splice(ix..ix, 1);
        cx.notify();
        text
    }

    fn send(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.input.read(cx).value().trim().to_string();
        if text.is_empty() {
            return;
        }
        self.input.update(cx, |s, cx| s.set_value("", window, cx));
        self.ask(text, cx);
    }

    fn ask(&mut self, text: String, cx: &mut Context<Self>) {
        let answer = format!("Verstanden. Ich schaue mir das an:\n\n> {}\n\n```python\ndef fix():\n    return \"simuliert\"\n```\n\nFertig, **alle Tests laufen**.", text.lines().next().unwrap_or(""));
        self.push(true, text, cx);
        self.list.scroll_to_end();
        let target = self.push(false, String::new(), cx);
        self.reply = cx.spawn(async move |this, cx| {
            let chars: Vec<char> = answer.chars().collect();
            for part in chars.chunks(6) {
                cx.background_executor().timer(Duration::from_millis(30)).await;
                let part: String = part.iter().collect();
                target.update(cx, |s, cx| s.push_str(&part, cx));
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    return;
                }
            }
        });
    }

    fn start_comment(&mut self, range: DiffLineRange, window: &mut Window, cx: &mut Context<Self>) {
        let state = cx.new(|cx| TextareaState::new(window, cx).auto_grow(2, 6).placeholder("Kommentar zur Zeile"));
        // The Diff takes focus after a line click, so focus the field one frame later.
        let field = state.clone();
        window.on_next_frame(move |window, cx| field.update(cx, |s, cx| s.focus(window, cx)));
        self.draft = Some((range, state));
        cx.notify();
    }

    fn send_comment(&mut self, cx: &mut Context<Self>) {
        let Some((range, state)) = self.draft.take() else { return };
        let body = state.read(cx).value().trim().to_string();
        cx.notify();
        if body.is_empty() {
            return;
        }
        self.diff.update(cx, |d, cx| d.set_selected_lines(Some(range.clone()), cx));
        let code = self.diff.read(cx).selected_text(cx);
        self.diff.update(cx, |d, cx| d.set_selected_lines(None, cx));
        self.comments.push(Comment {
            id: SharedString::from(format!("comment-{}", self.comments.len())).into(),
            range: range.clone(),
            body: body.clone().into(),
        });
        self.ask(format!("Kommentar zu `{}`: {body}\n\n```python\n{code}\n```", describe(&range)), cx);
    }

    fn render_chat(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let items: Rc<Vec<_>> = Rc::new(self.messages.iter().map(|m| (m.user, m.text.clone())).collect());
        v_flex()
            .size_full()
            .min_w_0()
            .child(
                list(self.list.clone(), move |ix, _, cx| {
                    let (user, text) = items[ix].clone();
                    div()
                        .w_full()
                        .px_3()
                        .py_1()
                        .child(
                            div()
                                .w_full()
                                .p_3()
                                .rounded_lg()
                                .when(user, |d| d.bg(cx.theme().muted))
                                .child(TextView::new(&text).selectable(true)),
                        )
                        .into_any_element()
                })
                .flex_1()
                .w_full(),
            )
            .child(
                h_flex()
                    .p_3()
                    .gap_2()
                    .items_end()
                    .border_t_1()
                    .border_color(cx.theme().border)
                    .child(div().flex_1().min_w_0().child(Textarea::new(&self.input).aria_label("Nachricht")))
                    .child(
                        Button::new("send")
                            .primary()
                            .label("Senden")
                            .on_click(cx.listener(|this, _, window, cx| this.send(window, cx))),
                    ),
            )
    }

    fn render_diff(&self, narrow: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let line = |id: ElementId, r: &DiffLineRange| {
            DiffAnnotation::line(id, DiffLinePosition::new(r.path().clone(), r.end_side(), r.end())).full_width()
        };
        let mut annotations: Vec<_> = self.comments.iter().map(|c| line(c.id.clone(), &c.range)).collect();
        if let Some((range, _)) = &self.draft {
            annotations.push(line("draft".into(), range));
        }
        let comments: Vec<_> = self.comments.iter().map(|c| (c.id.clone(), c.body.clone())).collect();
        let draft = self.draft.as_ref().map(|(_, s)| s.clone());
        let hub = cx.entity().downgrade();
        let tap = hub.clone();
        let split = self.diff.read(cx).mode() == DiffMode::Split;
        v_flex()
            .size_full()
            .min_w_0()
            .child(
                h_flex()
                    .p_2()
                    .gap_2()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .when(!narrow, |d| {
                        d.child(Button::new("split").small().label("Nebeneinander").selected(split).on_click(cx.listener(
                            move |this, _, _, cx| {
                                let mode = if split { DiffMode::Unified } else { DiffMode::Split };
                                this.diff.update(cx, |d, cx| d.set_mode(mode, cx));
                            },
                        )))
                    })
                    .child(Button::new("large").small().label("20.000 Zeilen").selected(self.large).on_click(cx.listener(
                        |this, _, _, cx| {
                            this.large = !this.large;
                            let files = files(this.large);
                            this.diff.update(cx, |d, cx| {
                                // The browser prepares colors on the UI thread; skip them for huge files.
                                if this.large {
                                    d.set_syntax_highlighter(|_, _| Vec::new(), cx);
                                } else {
                                    d.clear_syntax_highlighter(cx);
                                }
                                d.set_files(files, cx)
                            });
                            if this.large {
                                this.diff.update(cx, |d, cx| d.set_context_lines(None, cx));
                            }
                        },
                    ))),
            )
            .child(
                Diff::new(&self.diff)
                    .flex_1()
                    .w_full()
                    .soft_wrap(narrow)
                    .annotations(annotations)
                    .render_annotation(move |annotation, _, cx| {
                        if annotation.id() == &ElementId::from("draft") {
                            let (send, cancel) = (hub.clone(), hub.clone());
                            return v_flex()
                                .w_full()
                                .p_2()
                                .gap_2()
                                .children(draft.as_ref().map(|s| Textarea::new(s).aria_label("Kommentar")))
                                .child(
                                    h_flex()
                                        .gap_2()
                                        .child(Button::new("comment-send").small().primary().label("An KI senden").on_click(
                                            move |_, _, cx| _ = send.update(cx, |this, cx| this.send_comment(cx)),
                                        ))
                                        .child(Button::new("comment-cancel").small().ghost().label("Abbrechen").on_click(
                                            move |_, _, cx| {
                                                _ = cancel.update(cx, |this, cx| {
                                                    this.draft = None;
                                                    cx.notify();
                                                })
                                            },
                                        )),
                                );
                        }
                        let body = comments.iter().find(|(id, _)| id == annotation.id()).map(|(_, b)| b.clone());
                        v_flex()
                            .w_full()
                            .p_2()
                            .child(div().text_xs().text_color(cx.theme().muted_foreground).child("Dein Kommentar"))
                            .child(div().text_sm().child(body.unwrap_or_default()))
                    })
                    .on_add_annotation(cx.listener(|this, range: &DiffLineRange, window, cx| {
                        this.start_comment(range.clone(), window, cx)
                    }))
                    // Touch screens have no hover, so a tap on a line opens the comment there.
                    .when(narrow, |diff| {
                        diff.on_line_click(move |at: &DiffLinePosition, _, window, cx| {
                            let range = DiffLineRange::new(at.path().clone(), at.side(), at.line(), at.line());
                            _ = tap.update(cx, |this, cx| this.start_comment(range, window, cx));
                        })
                    }),
            )
    }
}

impl Render for Hub {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let narrow = window.viewport_size().width < px(NARROW);
        let show_diff = self.show_diff;
        if narrow && self.diff.read(cx).mode() == DiffMode::Split {
            self.diff.update(cx, |d, cx| d.set_mode(DiffMode::Unified, cx));
        }
        let root = v_flex().size_full().bg(cx.theme().background).text_color(cx.theme().foreground);
        if !narrow {
            return root.child(
                h_flex()
                    .size_full()
                    .items_start()
                    .child(div().w(relative(0.4)).h_full().border_r_1().border_color(cx.theme().border).child(self.render_chat(cx)))
                    .child(div().flex_1().min_w_0().h_full().child(self.render_diff(false, cx))),
            );
        }
        let tab = |id: &'static str, label: &'static str, on: bool, cx: &mut Context<Self>| {
            Button::new(id).label(label).selected(show_diff == on).on_click(cx.listener(move |this, _, _, cx| {
                this.show_diff = on;
                cx.notify();
            }))
        };
        root.child(
            h_flex()
                .p_2()
                .gap_2()
                .child(tab("tab-chat", "Chat", false, cx))
                .child(tab("tab-diff", "Änderungen", true, cx)),
        )
        .child(div().flex_1().min_h_0().w_full().child(if show_diff {
            self.render_diff(true, cx).into_any_element()
        } else {
            self.render_chat(cx).into_any_element()
        }))
    }
}

pub fn launch(cx: &mut App) {
    gpui_kit::init(cx);
    cx.text_system()
        .add_fonts(vec![
            Cow::Borrowed(include_bytes!("../fonts/IBMPlexSans-Regular.ttf").as_slice()),
            Cow::Borrowed(include_bytes!("../fonts/JetBrainsMono-Regular.ttf").as_slice()),
        ])
        .expect("fonts load");
    Theme::update(cx, |theme| {
        theme.font_family = "IBM Plex Sans".into();
        theme.mono_font_family = "JetBrains Mono".into();
    });
    gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| cx.new(|cx| Hub::new(window, cx)))
        .detach_and_log_err(cx);
    cx.activate(true);
}

#[cfg(target_family = "wasm")]
pub mod web {
    use std::cell::RefCell;
    thread_local! {
        static APP: RefCell<Option<gpui_kit::ApplicationHandle>> = const { RefCell::new(None) };
    }

    pub fn run() {
        use gpui_kit::web::{CanvasFontFallback, WebBackendPreference, WebPlatform};
        console_error_panic_hook::set_once();
        gpui_kit::platform::web_init();
        let platform = std::rc::Rc::new(WebPlatform::new_with_backend_and_font_fallback(
            false,
            WebBackendPreference::Auto,
            CanvasFontFallback::EmojiAndCjk,
        ));
        let app = gpui_kit::Application::with_platform(platform).with_assets(super::Icons);
        APP.with(|slot| *slot.borrow_mut() = Some(app.run_embedded(super::launch)));
    }
}

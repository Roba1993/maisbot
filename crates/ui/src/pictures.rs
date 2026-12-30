//! Pictures and other files in messages: chosen, pasted or dropped before they are sent, and shown in the conversation.
use std::{collections::HashMap, sync::Arc};

use base64::{Engine as _, prelude::BASE64_STANDARD};
use gpui_kit::component::{
    ActiveTheme as _, Icon, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
};
use gpui_kit::{assets::IconName, prelude::*, *};
use maisbot_api::{Call, Document, Picture, picture};

use crate::{
    app::{Maisbot, Pending},
    documents::Papers,
    look::scaled,
    platform,
};

pub struct Attached {
    shown: Arc<Image>,
    pub picture: Picture,
}

#[derive(Default)]
pub struct Pictures {
    /// They go along with the next message.
    pub attached: Vec<Attached>,
    pub papers: Papers,
    /// Pictures of the open session. Without a picture it is still on its way or gone.
    known: HashMap<String, Option<Arc<Image>>>,
    /// Shown over everything else.
    large: Option<Arc<Image>>,
    /// Files that are still read and made smaller.
    reading: usize,
}

fn image(kind: &str, data: Vec<u8>) -> Arc<Image> {
    let format = if kind == "image/png" { ImageFormat::Png } else { ImageFormat::Jpeg };
    Arc::new(Image::from_bytes(format, data))
}

/// What becomes of a chosen file.
enum Chosen {
    Picture(Attached),
    Document(String, Vec<u8>),
    /// It cannot be opened or is too large.
    Bad,
}

fn choose((name, data): platform::File) -> Chosen {
    match data.filter(|data| !data.is_empty() && data.len() <= Document::LIMIT) {
        None => Chosen::Bad,
        Some(data) => match attached(data.clone()) {
            Some(picture) => Chosen::Picture(picture),
            None => Chosen::Document(name, data),
        },
    }
}

fn attached(data: Vec<u8>) -> Option<Attached> {
    let (kind, data) = picture::fit(data).ok()?;
    let picture = Picture { kind: kind.into(), data: BASE64_STANDARD.encode(&data) };
    Some(Attached { shown: image(kind, data), picture })
}

impl Pictures {
    pub fn forget(&mut self) {
        (self.known, self.large) = (HashMap::new(), None);
        self.papers.leave();
    }

    pub fn is_ready(&self) -> bool {
        self.reading == 0 && self.papers.is_ready()
    }

    /// Whether nothing goes along with the next message.
    pub fn is_empty(&self) -> bool {
        self.attached.is_empty() && self.papers.is_empty()
    }

    pub fn take(&mut self) -> Vec<Picture> {
        self.attached.drain(..).map(|one| one.picture).collect()
    }

    pub fn receive(&mut self, id: String, picture: Picture) {
        if let Some(known) = self.known.get_mut(&id) {
            *known = BASE64_STANDARD.decode(&picture.data).ok().map(|data| image(&picture.kind, data));
        }
    }
}

impl Maisbot {
    /// Files that somebody pastes into the page or drops there. The app gets them in other ways.
    pub fn watch_pictures(cx: &mut Context<Self>) -> Task<()> {
        cx.spawn(async move |this, cx| {
            while platform::WEB {
                let Ok(files) = platform::page("dropped", Vec::new()).await else { return };
                if this.update(cx, |this, cx| this.attach(platform::files(&files), cx)).is_err() {
                    return;
                }
            }
        })
    }

    pub fn attach(&mut self, files: Vec<platform::File>, cx: &mut Context<Self>) {
        if files.is_empty() || !self.may_attach() {
            return;
        }
        self.pictures.reading += 1;
        self.error = None;
        let work = cx.background_spawn(async move { files.into_iter().map(choose).collect::<Vec<_>>() });
        cx.spawn(async move |this, cx| {
            let files = work.await;
            this.update(cx, |this, cx| {
                this.pictures.reading -= 1;
                for one in files {
                    let all = &mut this.pictures.attached;
                    let size = |all: &[Attached]| all.iter().map(|one| one.picture.data.len()).sum::<usize>();
                    let problem = match one {
                        Chosen::Bad => "file_bad",
                        Chosen::Document(name, data) => {
                            this.add_document(name, &data);
                            continue;
                        }
                        Chosen::Picture(one) if size(all) + one.picture.data.len() > Picture::LIMIT => "pictures_full",
                        Chosen::Picture(one) => {
                            all.push(one);
                            continue;
                        }
                    };
                    this.error = Some(this.language.get(problem));
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn may_attach(&self) -> bool {
        self.starting().is_some() || (self.chat.is_some() && self.may_edit())
    }

    pub fn attach_paths(&mut self, paths: &[std::path::PathBuf], cx: &mut Context<Self>) {
        self.attach(paths.iter().map(|path| platform::read(path)).collect(), cx);
    }

    /// Whether the clipboard has pictures or files. Text goes into the field as usual.
    pub fn paste(&mut self, item: &ClipboardItem, cx: &mut Context<Self>) -> bool {
        let (mut files, mut paths) = (Vec::new(), Vec::new());
        for entry in item.entries() {
            match entry {
                ClipboardEntry::Image(image) => files.push((String::new(), Some(image.bytes.clone()))),
                ClipboardEntry::ExternalPaths(found) => paths.extend(found.paths().iter().cloned()),
                ClipboardEntry::String(_) => {}
            }
        }
        paths.retain(|path| path.is_file());
        files.extend(paths.iter().map(|path| platform::read(path)));
        let any = !files.is_empty();
        self.attach(files, cx);
        any
    }

    fn choose_attachments(&mut self, cx: &mut Context<Self>) {
        if platform::WEB {
            return cx
                .spawn(async move |this, cx| {
                    let Ok(files) = platform::page("files", Vec::new()).await else { return };
                    this.update(cx, |this, cx| this.attach(platform::files(&files), cx)).ok();
                })
                .detach();
        }
        let options = PathPromptOptions { files: true, directories: false, multiple: true, prompt: None };
        let chosen = cx.prompt_for_paths(options);
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = chosen.await else { return };
            this.update(cx, |this, cx| this.attach_paths(&paths, cx)).ok();
        })
        .detach();
    }

    pub fn attach_button(&self, cx: &mut Context<Self>) -> Button {
        let button = Button::new("attach").small().ghost().icon(Icon::new(IconName::Paperclip));
        button.tooltip(self.language.get("attach_file")).on_click(cx.listener(|this, _, _, cx| this.choose_attachments(cx)))
    }

    /// What goes along with the message, above its buttons.
    pub fn render_attached(&self, cx: &mut Context<Self>) -> Option<Div> {
        if self.pictures.is_empty() && self.pictures.reading == 0 {
            return None;
        }
        let reading = (self.pictures.reading > 0).then(|| self.hint(self.language.get("picture_loading"), cx));
        let pictures: Vec<_> = self.pictures.attached.iter().map(|one| one.shown.clone()).collect();
        let pictures = pictures.into_iter().enumerate().map(|(ix, picture)| {
            let remove = Button::new(("detach", ix)).xsmall().icon(Icon::new(IconName::X));
            let remove = remove.tooltip(self.language.get("picture_remove")).on_click(cx.listener(move |this, _, _, cx| {
                if ix < this.pictures.attached.len() {
                    this.pictures.attached.remove(ix);
                }
                cx.notify();
            }));
            div()
                .relative()
                .child(frame(("attached", ix), Some(picture), 64., cx))
                .child(div().absolute().top_1().right_1().child(remove))
        });
        Some(h_flex().w_full().gap_2().flex_wrap().children(pictures).children(self.render_papers(cx)).children(reading))
    }

    /// Puts pictures of an earlier message to the next one.
    pub fn reattach(&mut self, ids: &[String]) {
        for shown in ids.iter().filter_map(|id| self.pictures.known.get(id).cloned().flatten()) {
            let kind = if shown.format() == ImageFormat::Png { "image/png" } else { "image/jpeg" };
            let picture = Picture { kind: kind.into(), data: BASE64_STANDARD.encode(shown.bytes()) };
            self.pictures.attached.push(Attached { shown, picture });
        }
    }

    /// Asks the hub for a picture that has come into view.
    pub fn load_picture(&mut self, id: &str) {
        let Some(chat) = &self.chat else { return };
        if !self.pictures.known.contains_key(id) {
            let session = chat.session.clone();
            self.pictures.known.insert(id.into(), None);
            self.call(Call::Picture { session, id: id.into() }, Pending::Picture { id: id.into() });
        }
    }

    pub fn known_pictures(&self) -> HashMap<String, Arc<Image>> {
        self.pictures.known.iter().filter_map(|(id, picture)| Some((id.clone(), picture.clone()?))).collect()
    }

    /// The picture that somebody clicked, until the next click or key.
    pub fn render_large(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let picture = self.pictures.large.clone()?;
        let page = div().id("large-picture").absolute().inset_0().p_8().bg(black().opacity(0.8)).occlude();
        let page = page.on_click(cx.listener(|this, _, _, cx| {
            this.pictures.large = None;
            cx.notify();
        }));
        Some(page.child(img(picture).size_full().object_fit(ObjectFit::ScaleDown)))
    }

    pub fn enlarge(&mut self, picture: Arc<Image>, cx: &mut Context<Self>) {
        self.pictures.large = Some(picture);
        cx.notify();
    }
}

/// A small picture that grows with a click. Without one its place stays the same.
pub fn frame(id: impl Into<ElementId>, picture: Option<Arc<Image>>, height: f32, cx: &mut Context<Maisbot>) -> Stateful<Div> {
    small(id, picture, height, cx.entity().downgrade(), cx)
}

pub fn small(
    id: impl Into<ElementId>,
    picture: Option<Arc<Image>>,
    height: f32,
    maisbot: WeakEntity<Maisbot>,
    cx: &App,
) -> Stateful<Div> {
    let frame = div().id(id).h(scaled(height)).min_w(scaled(height / 2.)).max_w_full().rounded_md().overflow_hidden();
    let frame = frame.border_1().border_color(cx.theme().border).bg(cx.theme().background);
    let Some(picture) = picture else { return frame };
    let shown = img(picture.clone()).h(scaled(height)).max_w_full().object_fit(ObjectFit::Contain);
    frame.cursor_pointer().child(shown).on_click(move |_, _, cx| {
        _ = maisbot.update(cx, |this, cx| this.enlarge(picture.clone(), cx));
    })
}

#[cfg(test)]
mod tests {
    use super::{Chosen, attached, choose};

    #[test]
    fn only_pictures_can_be_attached() {
        let logo = include_bytes!("../../../assets/logo/apple-touch-icon.png").to_vec();
        let one = attached(logo).unwrap();
        assert_eq!(one.picture.kind, "image/png");
        assert!(one.picture.data.starts_with("iVBORw0KGgo"));
        assert!(attached(b"text".to_vec()).is_none() && attached(Vec::new()).is_none());
        let choose = |data: Option<&[u8]>| choose(("a".into(), data.map(<[u8]>::to_vec)));
        assert!(matches!(choose(Some(b"text")), Chosen::Document(name, data) if name == "a" && data == b"text"));
        assert!(matches!(choose(None), Chosen::Bad) && matches!(choose(Some(b"")), Chosen::Bad));
    }
}

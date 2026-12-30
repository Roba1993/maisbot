//! Documents in messages: sent to the hub as soon as they are chosen, and shown with their names.
use base64::{Engine as _, prelude::BASE64_STANDARD};
use gpui_kit::component::{
    ActiveTheme as _, Icon, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
};
use gpui_kit::{assets::IconName, prelude::*, *};
use maisbot_api::{Call, Document};

use crate::{
    app::{Maisbot, Pending},
    folders::size,
    look::scaled,
    platform,
    text::Language,
};

/// One that goes along with the next message.
pub struct Paper {
    /// Tells it apart from others with the same name.
    ticket: u64,
    name: String,
    size: u64,
    /// Comes when the hub has read it.
    document: Option<Document>,
    /// It was in an earlier message of the open session and belongs only there.
    again: bool,
}

#[derive(Default)]
pub struct Papers {
    all: Vec<Paper>,
    last: u64,
}

impl Papers {
    pub fn is_empty(&self) -> bool {
        self.all.is_empty()
    }

    pub fn is_ready(&self) -> bool {
        self.all.iter().all(|paper| paper.document.is_some())
    }

    pub fn first_name(&self) -> Option<&str> {
        self.all.first().map(|paper| paper.name.as_str())
    }

    pub fn take(&mut self) -> Vec<String> {
        self.all.drain(..).filter_map(|paper| paper.document).map(|document| document.id).collect()
    }

    /// Forgets what the hub will no longer answer.
    pub fn lose(&mut self) {
        self.all.retain(|paper| paper.document.is_some());
    }

    /// Another session is opened.
    pub fn leave(&mut self) {
        self.all.retain(|paper| !paper.again);
    }

    pub fn receive(&mut self, ticket: u64, document: Option<Document>) {
        match document {
            Some(document) => {
                if let Some(paper) = self.all.iter_mut().find(|paper| paper.ticket == ticket) {
                    paper.document = Some(document);
                }
            }
            None => self.all.retain(|paper| paper.ticket != ticket),
        }
    }

    pub fn put_again(&mut self, documents: Vec<Document>) {
        for document in documents {
            self.last += 1;
            let (name, size) = (document.name.clone(), document.size);
            self.all.push(Paper { ticket: self.last, name, size, document: Some(document), again: true });
        }
    }
}

/// `offer.pdf · 1.2 MB`
fn label(name: &str, bytes: u64) -> String {
    format!("{name} · {}", size(bytes))
}

impl Maisbot {
    /// Sends it to the hub, which reads it while the user goes on writing.
    pub fn add_document(&mut self, name: String, data: &[u8]) {
        if self.send.is_none() {
            return self.error = Some(self.language.get("file_offline"));
        }
        let papers = &mut self.pictures.papers;
        papers.last += 1;
        let ticket = papers.last;
        papers.all.push(Paper { ticket, name: name.clone(), size: data.len() as u64, document: None, again: false });
        self.call(Call::AddDocument { name, data: BASE64_STANDARD.encode(data) }, Pending::AddDocument { ticket });
    }

    /// The names of what goes along with the message.
    pub fn render_papers(&self, cx: &mut Context<Self>) -> Vec<Div> {
        let muted = cx.theme().muted_foreground;
        let chips = self.pictures.papers.all.iter().map(|paper| {
            let ticket = paper.ticket;
            let remove = Button::new(("paper-remove", ticket as usize)).xsmall().ghost().icon(Icon::new(IconName::X));
            let remove = remove.tooltip(self.language.get("file_remove")).on_click(cx.listener(move |this, _, _, cx| {
                this.pictures.papers.receive(ticket, None);
                cx.notify();
            }));
            let state = match &paper.document {
                None => Some("file_loading"),
                Some(document) if !document.readable => Some("file_unreadable"),
                Some(_) => None,
            };
            h_flex()
                .max_w_full()
                .px_2()
                .py_1()
                .gap_2()
                .text_sm()
                .border_1()
                .border_color(cx.theme().border)
                .bg(cx.theme().background)
                .rounded_md()
                .child(Icon::new(IconName::File).small().text_color(muted))
                .child(div().min_w_0().max_w(scaled(260.)).truncate().child(paper.name.clone()))
                .child(div().flex_none().text_color(muted).child(size(paper.size)))
                .children(state.map(|key| div().min_w_0().text_color(muted).child(self.language.get(key))))
                .child(remove)
        });
        chips.collect()
    }

    /// Lets the user save what the hub has sent.
    pub fn save_document(&mut self, name: String, data: String, cx: &mut Context<Self>) {
        if platform::WEB {
            return cx.spawn(async move |_, _| drop(platform::page("save", vec![Some(name), Some(data)]).await)).detach();
        }
        let Ok(data) = BASE64_STANDARD.decode(data) else { return };
        let chosen = cx.prompt_for_new_path(&platform::downloads(), Some(&name));
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(path))) = chosen.await else { return };
            let written = cx.background_spawn(async move { platform::write(&path, &data) }).await;
            if !written {
                this.update(cx, |this, cx| {
                    this.error = Some(this.language.get("file_not_saved"));
                    cx.notify();
                })
                .ok();
            }
        })
        .detach();
    }
}

/// The documents of a sent message. A click saves the original.
pub fn buttons(ix: usize, session: &str, all: &[Document], language: Language, maisbot: &WeakEntity<Maisbot>) -> Div {
    let buttons = all.iter().enumerate().map(|(n, document)| {
        let (maisbot, session, document) = (maisbot.clone(), session.to_owned(), document.clone());
        let button = Button::new(("document", ix * 100 + n)).small().max_w_full().icon(Icon::new(IconName::File));
        let button = button.label(label(&document.name, document.size)).tooltip(language.get("file_save"));
        button.on_click(move |_, _, cx| {
            _ = maisbot.update(cx, |this, _| {
                let call = Call::Document { session: session.clone(), id: document.id.clone() };
                this.call(call, Pending::Document { name: document.name.clone() });
            });
        })
    });
    let buttons: Vec<_> = buttons.collect();
    h_flex().max_w_full().gap_2().flex_wrap().children(buttons)
}

#[cfg(test)]
mod tests {
    use maisbot_api::Document;

    use super::{Paper, Papers};

    #[test]
    fn only_read_documents_are_sent() {
        let document = |id: &str| Document { id: id.into(), name: "a.pdf".into(), size: 1, readable: true };
        let paper = |ticket| Paper { ticket, name: "a.pdf".into(), size: 1, document: None, again: false };
        let mut papers = Papers { all: vec![paper(1), paper(2), paper(3)], last: 3 };
        papers.receive(1, Some(document("x")));
        papers.receive(2, None);
        assert!(!papers.is_ready());
        papers.lose();
        papers.put_again(vec![document("y")]);
        assert!(papers.is_ready());
        papers.leave();
        assert_eq!((papers.take(), papers.is_empty()), (vec!["x".into()], true));
    }
}

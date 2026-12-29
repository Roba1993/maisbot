//! Brings the work of a session to a Git server: where to, what exactly, and then the push.
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Input, InputState, Textarea, TextareaState},
    switch::Switch,
    v_flex,
};
use gpui_kit::{prelude::*, *};
use maisbot_api::{Call, FileState, GitLogin, PROOF_NEEDED, PublishPlan, Published, PullRequest, Reply, Role};

use crate::{
    app::{Maisbot, Pending},
    look::scaled,
};

/// More names than this only make the list longer.
const SHOWN: usize = 500;
const GITHUB: &str = "github.com";
/// Where GitHub makes a key, with the right permissions already chosen.
const GITHUB_KEY: &str = "https://github.com/settings/personal-access-tokens/new?name=Maisbot&contents=write&pull_requests=write";

pub struct Publish {
    session: String,
    address: Entity<InputState>,
    key: Entity<InputState>,
    name: Entity<InputState>,
    email: Entity<InputState>,
    branch: Entity<InputState>,
    message: Entity<InputState>,
    about: Entity<TextareaState>,
    /// The user wants another address or login.
    edit: bool,
    pull: bool,
    plan: Option<PublishPlan>,
    done: Option<Published>,
    busy: bool,
}

/// What an answer of the hub belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Address,
    Login,
    Plan,
    Push,
}

fn host(address: &str) -> &str {
    address.split("://").last().and_then(|rest| rest.split('/').next()).unwrap_or_default()
}

impl Publish {
    fn new(session: String, address: &str, window: &mut Window, cx: &mut Context<Maisbot>) -> Self {
        let mut field = |text: &str, hint: &str| {
            let (text, hint) = (text.to_owned(), hint.to_owned());
            cx.new(|cx| InputState::new(window, cx).placeholder(hint).default_value(text))
        };
        let address = field(address, "https://github.com/name/projekt");
        let (key, name, email, branch, message) = (field("", ""), field("", ""), field("", ""), field("", ""), field("", ""));
        key.update(cx, |state, cx| state.set_masked(true, window, cx));
        let about = cx.new(|cx| TextareaState::new(window, cx).auto_grow(2, 8));
        Self {
            session,
            address,
            key,
            name,
            email,
            branch,
            message,
            about,
            edit: false,
            pull: false,
            plan: None,
            done: None,
            busy: false,
        }
    }
}

impl Maisbot {
    /// Address of the session's project and the user's login for it.
    fn git_place(&self) -> (Option<String>, Option<GitLogin>) {
        let project = self.current().map(|info| info.project.clone());
        let address = self.projects().iter().find(|project_| Some(&project_.id) == project.as_ref()).and_then(|p| p.git.clone());
        let login = address.as_ref().and_then(|address| self.overview().git.iter().find(|login| login.host == host(address)));
        let login = login.cloned();
        (address, login)
    }

    pub fn open_publish(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.current().map(|info| info.id.clone()) else { return };
        let (address, login) = self.git_place();
        self.plan = None;
        self.publish = Some(Publish::new(session, address.as_deref().unwrap_or_default(), window, cx));
        if login.is_some() {
            self.prepare_push(cx);
        }
        cx.notify();
    }

    fn publish_call(&mut self, step: Step, call: Call, cx: &mut Context<Self>) {
        let Some(publish) = &mut self.publish else { return };
        (publish.busy, self.error) = (true, None);
        let session = publish.session.clone();
        self.call(call.clone(), Pending::Publish { session, step, call: Box::new(call) });
        cx.notify();
    }

    fn prepare_push(&mut self, cx: &mut Context<Self>) {
        let Some(publish) = &mut self.publish else { return };
        publish.done = None;
        let text = |field: &Entity<InputState>| Some(field.read(cx).value().trim().to_owned()).filter(|text| !text.is_empty());
        let (branch, message) = (text(&publish.branch), text(&publish.message));
        let session = publish.session.clone();
        self.publish_call(Step::Plan, Call::PreparePush { session, branch, message }, cx);
    }

    fn save_git_address(&mut self, cx: &mut Context<Self>) {
        let (Some(publish), Some(info)) = (&self.publish, self.current()) else { return };
        let address = publish.address.read(cx).value().trim().to_owned();
        self.publish_call(Step::Address, Call::SetGit { project: info.project.clone(), address }, cx);
    }

    fn save_git_login(&mut self, cx: &mut Context<Self>) {
        let (Some(publish), (Some(address), _)) = (&self.publish, self.git_place()) else { return };
        let text = |field: &Entity<InputState>| field.read(cx).value().trim().to_owned();
        let login = GitLogin { host: host(&address).into(), name: text(&publish.name), email: text(&publish.email) };
        let secret = text(&publish.key);
        self.publish_call(Step::Login, Call::SaveGitLogin { login, secret }, cx);
    }

    fn push(&mut self, cx: &mut Context<Self>) {
        let Some(publish) = &self.publish else { return };
        let Some(plan) = &publish.plan else { return };
        let title = publish.message.read(cx).value().trim().to_owned();
        let text = publish.about.read(cx).value().trim().to_owned();
        let pull = (publish.pull && self.may_pull(plan)).then_some(PullRequest { title, text });
        let call =
            Call::Push { session: publish.session.clone(), branch: plan.branch.clone(), commit: plan.commit.clone(), pull };
        self.publish_call(Step::Push, call, cx);
    }

    /// A pull request leads from another branch to the main one.
    fn may_pull(&self, plan: &PublishPlan) -> bool {
        plan.main.as_ref().is_some_and(|main| *main != plan.branch)
    }

    pub fn publish_answer(
        &mut self,
        (session, step, call): (String, Step, Call),
        result: Result<Reply, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(publish) = self.publish.as_mut().filter(|publish| publish.session == session) else { return };
        publish.busy = false;
        match (step, result) {
            (_, Err(error)) if error == PROOF_NEEDED => {
                let pending = Pending::Publish { session, step, call: Box::new(call.clone()) };
                self.call_with_passkey(call, pending, window, cx);
            }
            // The page then asks for what is missing.
            (Step::Plan, Err(error)) if error.starts_with("the project has no Git") || error.starts_with("you have no login") => {
            }
            (_, Err(error)) => self.error = Some(self.language.get(&error)),
            (Step::Address | Step::Login, Ok(_)) => {
                publish.edit = false;
                publish.key.update(cx, |state, cx| state.set_value("", window, cx));
                self.prepare_push(cx);
            }
            (_, Ok(Reply::Publish(plan))) => {
                publish.branch.update(cx, |state, cx| state.set_value(plan.branch.clone(), window, cx));
                publish.message.update(cx, |state, cx| state.set_value(plan.message.clone(), window, cx));
                publish.plan = Some(plan);
            }
            (_, Ok(Reply::Published(done))) => (publish.done, publish.plan) = (Some(done), None),
            _ => {}
        }
        cx.notify();
    }

    pub fn render_publish(&self, publish: &Publish, cx: &mut Context<Self>) -> AnyElement {
        let text = |key| self.language.get(key);
        let close = Button::new("publish-close").small().ghost().label(text("close"));
        let close = close.on_click(cx.listener(|this, _, _, cx| {
            this.publish = None;
            cx.notify();
        }));
        let head = h_flex().w_full().gap_2().child(div().flex_1().text_lg().child(text("publish"))).child(close);
        let page = v_flex().id("publish").size_full().p_4().gap_4().items_start().overflow_y_scroll().child(head);
        let form = v_flex().w_full().max_w(scaled(640.)).gap_4().items_start();
        let (address, login) = self.git_place();
        let form = match (&address, &login) {
            (Some(address), Some(login)) if !publish.edit => self.render_push(form, publish, address, login, cx),
            _ => self.render_git_place(form, publish, address.as_deref(), login.as_ref(), cx),
        };
        page.child(form).into_any_element()
    }

    fn labelled(&self, key: &str, field: impl IntoElement) -> Div {
        v_flex().w_full().gap_1().child(self.language.get(key)).child(field)
    }

    /// Asks for the address first, and then for a login that fits to it.
    fn render_git_place(
        &self,
        form: Div,
        publish: &Publish,
        address: Option<&str>,
        login: Option<&GitLogin>,
        cx: &mut Context<Self>,
    ) -> Div {
        let text = |key| self.language.get(key);
        let owner = self.current().and_then(|info| self.projects().iter().find(|project| project.id == info.project));
        let owner = owner.is_some_and(|project| project.role >= Role::Owner);
        let save = Button::new("git-address").small().disabled(publish.busy || !owner).label(text("save"));
        let save =
            save.when(address.is_none(), |save| save.primary()).on_click(cx.listener(|this, _, _, cx| this.save_git_address(cx)));
        let field = Input::new(&publish.address).disabled(!owner).aria_label(text("git_address"));
        let form = form
            .child(self.labelled("git_address", h_flex().w_full().gap_2().child(div().flex_1().child(field)).child(save)))
            .child(self.hint(text("git_address_hint"), cx));
        let Some(address) = address else { return form };
        let host = host(address).to_owned();
        let title = match login {
            Some(login) => format!("{}: {} ({host})", text("git_login"), login.name),
            None => format!("{}: {host}", text("git_login")),
        };
        let github = host == GITHUB;
        let make = github.then(|| {
            let make = Button::new("git-make-key").small().label(text("git_make_key"));
            make.on_click(|_, _, cx| cx.open_url(GITHUB_KEY))
        });
        let hint = text(if github { "git_key_github" } else { "git_key_other" });
        let person = (!github).then(|| {
            h_flex()
                .w_full()
                .gap_2()
                .child(self.labelled("name", Input::new(&publish.name).aria_label(text("name"))))
                .child(self.labelled("email", Input::new(&publish.email).aria_label(text("email"))))
        });
        let save = Button::new("git-login").small().primary().disabled(publish.busy).label(text("save"));
        let save = save.on_click(cx.listener(|this, _, _, cx| this.save_git_login(cx)));
        let remove = login.map(|login| {
            let host = login.host.clone();
            let button = Button::new("git-logout").small().ghost().label(text("git_forget"));
            button.on_click(cx.listener(move |this, _, _, cx| {
                this.call(Call::DeleteGitLogin { host: host.clone() }, Pending::Nothing);
                cx.notify();
            }))
        });
        let back = login.map(|_| {
            let button = Button::new("git-back").small().ghost().label(text("back"));
            button.on_click(cx.listener(|this, _, _, cx| {
                if let Some(publish) = &mut this.publish {
                    publish.edit = false;
                }
                this.prepare_push(cx);
            }))
        });
        form.child(div().pt_2().font_weight(FontWeight::BOLD).child(title))
            .child(self.hint(hint, cx))
            .children(make)
            .child(self.labelled("key", Input::new(&publish.key).aria_label(text("key"))))
            .children(person)
            .children(self.access.proof.as_ref().map(|proof| self.render_proof(proof, cx)))
            .child(h_flex().gap_2().child(save).children(back).children(remove))
            .child(self.hint(text("git_key_safe"), cx))
    }

    fn render_push(&self, form: Div, publish: &Publish, address: &str, login: &GitLogin, cx: &mut Context<Self>) -> Div {
        let text = |key| self.language.get(key);
        let change = Button::new("git-edit").small().ghost().label(text("change"));
        let change = change.on_click(cx.listener(|this, _, _, cx| {
            if let Some(publish) = &mut this.publish {
                publish.edit = true;
            }
            cx.notify();
        }));
        let place = h_flex()
            .w_full()
            .gap_2()
            .child(div().flex_1().min_w_0().child(self.hint(format!("{address} · {}", login.name).into(), cx)))
            .child(change);
        let form = form.child(place);
        if let Some(done) = &publish.done {
            let open = done.link.clone().map(|link| {
                let button = Button::new("publish-open").small().primary();
                let button = button.label(text(if done.pull { "open_pull" } else { "open_link" }));
                button.on_click(move |_, _, cx| cx.open_url(&link))
            });
            let problem = done.problem.clone().map(|problem| div().text_color(cx.theme().danger).child(problem));
            return form
                .child(format!("{} {}", text("pushed_to"), done.branch))
                .children(problem.map(|problem| v_flex().gap_1().child(text("no_pull")).child(problem)))
                .children(open);
        }
        let form = form
            .child(self.labelled("git_message", Input::new(&publish.message).aria_label(text("git_message"))))
            .child(self.labelled("git_branch", Input::new(&publish.branch).aria_label(text("git_branch"))));
        let same = |plan: &&PublishPlan| {
            let value = |field: &Entity<InputState>| field.read(cx).value().trim().to_owned();
            plan.branch == value(&publish.branch) && plan.message == value(&publish.message)
        };
        let Some(plan) = publish.plan.as_ref().filter(same) else {
            let label = text(if publish.busy { "loading" } else { "git_look" });
            let look = Button::new("publish-look").small().primary().disabled(publish.busy).label(label);
            return form.child(look.on_click(cx.listener(|this, _, _, cx| this.prepare_push(cx))));
        };
        let theme = cx.theme();
        let (red, green, muted) = (theme.danger, theme.success, theme.muted_foreground);
        let commits: Vec<_> = plan.commits.iter().map(|commit| div().child(format!("• {commit}"))).collect();
        let files = plan.files.iter().take(SHOWN).map(|file| {
            let (key, color) = match file.state {
                FileState::New => ("file_new", green),
                FileState::Deleted => ("file_deleted", red),
                _ => ("file_changed", muted),
            };
            let state = div().w(scaled(110.)).flex_none().text_sm().text_color(color).child(text(key));
            h_flex().gap_2().child(state).child(div().min_w_0().child(file.path.clone()))
        });
        let files: Vec<_> = files.collect();
        let more = plan.files.len().saturating_sub(SHOWN);
        let nothing = plan.commits.is_empty();
        let may_pull = self.may_pull(plan);
        let pull = may_pull.then(|| {
            let switch = Switch::new("publish-pull").checked(publish.pull).label(text("with_pull"));
            let switch = switch.on_click(cx.listener(|this, on: &bool, _, cx| {
                if let Some(publish) = &mut this.publish {
                    publish.pull = *on;
                }
                cx.notify();
            }));
            let about =
                publish.pull.then(|| self.labelled("pull_text", Textarea::new(&publish.about).aria_label(text("pull_text"))));
            v_flex().w_full().gap_2().items_start().child(switch).children(about)
        });
        // Without new commits only a pull request is left to do.
        let idle = nothing && !(may_pull && publish.pull);
        let label = if publish.busy { "loading" } else { "push" };
        let push = Button::new("publish-push").small().primary().disabled(publish.busy || idle).label(text(label));
        let to_main = plan.main.as_ref() == Some(&plan.branch);
        form.when(to_main, |form| form.child(div().text_color(cx.theme().warning).child(text("push_to_main"))))
            .child(if nothing {
                v_flex().child(text("nothing_to_push"))
            } else {
                let list = v_flex().w_full().gap_1().children(files);
                let list = list.when(more > 0, |list| list.child(format!("+ {more}")));
                v_flex().w_full().gap_3().child(v_flex().gap_1().children(commits)).child(list)
            })
            .children(pull)
            .child(push.on_click(cx.listener(|this, _, _, cx| this.push(cx))))
    }
}

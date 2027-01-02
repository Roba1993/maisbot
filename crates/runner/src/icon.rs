//! The runner with a symbol in the menu bar of macOS. The main thread belongs to the menu, the work runs beside it.
use std::{
    convert::Infallible,
    env,
    os::unix::process::CommandExt as _,
    process::Command,
    sync::{Arc, Mutex},
};

use anyhow::Result;
use maisbot_pair::Login;
use maisbot_protocol::{FromRunner, Size, VmAction};
use maisbot_tray::{Action, Chosen, Field, Link, Settings, State, Vm};
use tokio::{runtime::Runtime, sync::mpsc};

use crate::{
    Device, Runner, autostart, connect, load,
    menu::{Known, Menu},
    stop_signal,
    stored::{DISK, MAX_VMS, Stored, host_name, usual_size, variable},
    work,
};

/// Why the work ends.
enum End {
    Quit,
    Restart,
}

/// What a variable decides is shown with its value, although it cannot be changed.
fn field<T: Clone>(name: &str, chosen: &Option<T>, usual: T, read: impl Fn(&str) -> Option<T>) -> Field<T> {
    match variable(name) {
        Some(given) => Field { value: read(&given), usual, fixed: Some(format!("MAISBOT_{name}")) },
        None => Field { value: chosen.clone(), usual, fixed: None },
    }
}

fn settings(stored: &Stored, has: (u32, u32)) -> Settings {
    let (cpus, memory) = usual_size(has);
    let number = |text: &str| text.parse().ok();
    let gigabytes = |text: &str| text.trim_end_matches(['G', 'g']).parse().ok();
    Settings {
        name: field("DEVICE", &stored.name, host_name(), |name| Some(name.into())),
        max_vms: field("MAX_VMS", &stored.max_vms, MAX_VMS, number),
        cpus: field("VM_CPUS", &stored.cpus, cpus, number),
        memory: field("VM_MEMORY", &stored.memory, memory, gigabytes),
        disk: field("VM_DISK", &stored.disk, DISK, gigabytes),
    }
}

/// What a variable decides stays as it was, so it counts again without the variable. Returns whether the runner has to
/// start again for the rest; the size of VMs counts at once.
fn save(runner: &Runner, menu: &Menu, chosen: Chosen) -> Result<bool> {
    let old = Stored::load(&runner.data)?;
    let before = (old.name(), old.max_vms()?);
    fn pick<T>(name: &str, new: Option<T>, old: Option<T>) -> Option<T> {
        if variable(name).is_some() { old } else { new }
    }
    let new = Stored {
        name: pick("DEVICE", chosen.name, old.name),
        max_vms: pick("MAX_VMS", chosen.max_vms, old.max_vms),
        cpus: pick("VM_CPUS", chosen.cpus, old.cpus),
        memory: pick("VM_MEMORY", chosen.memory, old.memory),
        disk: pick("VM_DISK", chosen.disk, old.disk),
    };
    new.save(&runner.data)?;
    *runner.usual.lock().unwrap() = new.limits(runner.has)?;
    menu.send(FromRunner::Usual(runner.usual()?));
    menu.changed();
    Ok(before != (new.name(), new.max_vms()?))
}

fn show(state: &Mutex<State>, known: &Known, settings: Option<Settings>) {
    let mut state = state.lock().unwrap();
    if let Some(settings) = settings {
        state.settings = settings;
    }
    let size = |size: Size| maisbot_tray::Size { cpus: size.cpus, memory: size.memory, disk: size.disk };
    state.link = match known {
        Known { connected: true, .. } => Link::Connected,
        Known { blocked: true, .. } => Link::Blocked,
        _ => Link::Waiting,
    };
    state.problem.clone_from(&known.problem);
    let vm = |vm: &maisbot_protocol::DeviceVm| Vm {
        id: vm.session.clone(),
        title: vm.title.clone(),
        project: vm.project.clone(),
        runs: vm.runs,
        working: vm.working,
        busy: known.busy.contains(&vm.session),
        size: size(vm.size),
        usual: size(vm.usual),
    };
    state.vms = known.vms.as_ref().map(|vms| vms.iter().map(vm).collect());
}

/// Does what the user has chosen, until the runner ends or starts again.
async fn listen(mut actions: mpsc::UnboundedReceiver<Action>, runner: Arc<Runner>, menu: Menu, state: Arc<Mutex<State>>) -> End {
    let data = runner.data.clone();
    let mut connects = false;
    let (done, mut over) = mpsc::channel(1);
    loop {
        let action = tokio::select! {
            Some(action) = actions.recv() => action,
            Some(result) = over.recv() => {
                connects = false;
                match result {
                    Ok(()) => return End::Restart,
                    Err(error) => maisbot_tray::failed(format!("{error:#}")),
                }
                continue;
            }
            else => return End::Quit,
        };
        let result = match action {
            Action::Start(id) => {
                menu.ask(id, VmAction::Start);
                Ok(())
            }
            Action::Stop(id) => {
                menu.ask(id, VmAction::Stop);
                Ok(())
            }
            Action::Restart(id) => {
                menu.ask(id, VmAction::Restart);
                Ok(())
            }
            Action::Delete(id) => {
                menu.ask(id, VmAction::Delete);
                Ok(())
            }
            Action::Autostart(on) => {
                let result = autostart::set(&data, on);
                state.lock().unwrap().autostart = autostart::is_on();
                result
            }
            Action::Connect(hub) if !connects => {
                connects = true;
                let (data, done) = (data.clone(), done.clone());
                // Waits until the user has allowed it in the browser.
                tokio::task::spawn_blocking(move || {
                    let open = |_: &str, link: &str| drop(Command::new("/usr/bin/open").arg(link).status());
                    let result = Stored::load(&data).and_then(|stored| connect(&data, &stored, &hub, open));
                    done.blocking_send(result).ok();
                });
                Ok(())
            }
            Action::Connect(_) => Ok(()),
            Action::Resize(id, size, restart) => {
                let size = Size { cpus: size.cpus, memory: size.memory, disk: size.disk };
                menu.ask(id, VmAction::Resize { size, restart });
                Ok(())
            }
            Action::Save(chosen) => match save(&runner, &menu, chosen) {
                Ok(true) => return End::Restart,
                Ok(false) => Ok(()),
                Err(error) => Err(error),
            },
            Action::RestartRunner => return End::Restart,
            Action::Quit => return End::Quit,
        };
        if let Err(error) = result {
            maisbot_tray::failed(format!("{error:#}"));
        }
    }
}

/// Ends this process for a new one. The VMs go on running. It cannot be the same process with the new program,
/// because macOS gives a process that was replaced no symbol in the menu bar any more.
fn restart() -> Result<Infallible> {
    if autostart::is_child() {
        // launchd starts the runner again after an error, and would end a process that we start ourselves.
        std::process::exit(1);
    }
    // In a group of its own, so it does not end together with this one.
    Command::new(env::current_exe()?).args(env::args_os().skip(1)).process_group(0).spawn()?;
    std::process::exit(0);
}

pub fn run(runtime: &Runtime, device: Device, stored: Stored) -> Result<()> {
    let data = device.folder.clone();
    let runner = {
        let _inside = runtime.enter();
        Runner::new(&data, &stored)?
    };
    // Without a key the menu offers to get one.
    let login = Login::load(&data.join("hub.json")).ok();
    let log = data.join("runner.log");
    let state = Arc::new(Mutex::new(State {
        link: if login.is_some() { Link::Waiting } else { Link::New },
        hub: login.as_ref().map(|login| login.hub.clone()),
        max_vms: runner.max_vms as u32,
        autostart: autostart::is_on(),
        settings: settings(&stored, load::device()),
        has: load::device(),
        log: log.exists().then(|| log.to_string_lossy().into_owned()),
        ..Default::default()
    }));
    let menu = Menu::new({
        let (state, data) = (state.clone(), data.clone());
        move |known, problem| {
            // The hub can change them too.
            let settings = Stored::load(&data).ok().map(|stored| settings(&stored, load::device()));
            show(&state, known, settings);
            maisbot_tray::update();
            if let Some(problem) = problem {
                maisbot_tray::failed(problem);
            }
        }
    });
    let (act, actions) = mpsc::unbounded_channel();
    runtime.spawn({
        let state = state.clone();
        async move {
            let serve = async {
                if let Some(login) = &login {
                    // The menu also has to work while this takes long or fails.
                    if let Err(error) = runner.vms.prepare().await {
                        tracing::error!("{error:#}");
                        menu.lost(&error);
                        maisbot_tray::failed(format!("{error:#}"));
                    } else {
                        work(&runner, login, &device, &menu).await;
                        // The hub does not know this device any more, so nobody can use its VMs.
                        runner.stop_all().await;
                    }
                }
                std::future::pending::<()>().await
            };
            let end = tokio::select! {
                () = serve => End::Quit,
                end = listen(actions, runner.clone(), menu.clone(), state) => end,
                () = stop_signal() => End::Quit,
            };
            if matches!(end, End::Restart) {
                tracing::info!("starting again");
                let Err(error) = restart();
                tracing::error!("could not start again: {error:#}");
            }
            runner.stop_all().await;
            std::process::exit(0);
        }
    });
    maisbot_tray::run(state, move |action| drop(act.send(action)));
    Ok(())
}

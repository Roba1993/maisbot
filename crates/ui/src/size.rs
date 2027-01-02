//! How large the VMs of a device or a project or a single VM are, chosen with sliders.
use std::{cell::Cell, rc::Rc};

use gpui_kit::component::{
    ActiveTheme as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    slider::{Slider, SliderEvent, SliderState},
    v_flex,
};
use gpui_kit::{assets::IconName, prelude::*, *};
use maisbot_api::{DeviceInfo, Size};

use crate::{app::Maisbot, look::scaled, text::Language};

const MEMORY: [u32; 16] = [1, 2, 3, 4, 6, 8, 12, 16, 24, 32, 48, 64, 96, 128, 192, 256];
const DISK: [u32; 11] = [10, 20, 30, 50, 75, 100, 150, 200, 300, 500, 1000];
/// As long as no device is there that could say more.
const CPUS: u32 = 16;

/// What applies without a choice. The value is missing if it differs between devices or is not known.
type Usual = Option<u32>;

struct Choice {
    steps: Vec<u32>,
    /// The default itself has none.
    usual: Option<Usual>,
    slider: Entity<SliderState>,
    /// Whether the user has chosen the value. Otherwise the slider shows the default.
    own: Rc<Cell<bool>>,
}

/// What can be chosen, always with the values that count now.
fn steps(all: impl IntoIterator<Item = u32>, most: u32, now: [Option<u32>; 2]) -> Vec<u32> {
    let mut steps: Vec<_> = all.into_iter().filter(|step| *step <= most).chain(now.into_iter().flatten()).collect();
    steps.sort_unstable();
    steps.dedup();
    steps
}

/// What all have in common.
fn common(all: impl Iterator<Item = Size>) -> Size {
    let same = |a: Option<u32>, b| a.filter(|_| a == b);
    let both =
        |a: Size, b: Size| Size { cpus: same(a.cpus, b.cpus), memory: same(a.memory, b.memory), disk: same(a.disk, b.disk) };
    all.reduce(both).unwrap_or_default()
}

/// Where a value is on the slider.
fn place(steps: &[u32], value: Option<u32>) -> f32 {
    value.and_then(|value| steps.iter().position(|step| *step == value)).unwrap_or_default() as f32
}

impl Choice {
    fn new(
        all: impl IntoIterator<Item = u32>,
        most: u32,
        now: Option<u32>,
        usual: Option<Usual>,
        cx: &mut Context<Maisbot>,
    ) -> Self {
        let steps = steps(all, most, [now, usual.flatten()]);
        let place = place(&steps, now.or(usual.flatten()));
        // A slider needs two places.
        let last = steps.len().saturating_sub(1).max(1) as f32;
        let slider = cx.new(|_| SliderState::new().min(0.).max(last).step(1.).default_value(place));
        let own = Rc::new(Cell::new(now.is_some()));
        cx.observe(&slider, |_, _, cx| cx.notify()).detach();
        cx.subscribe(&slider, {
            let own = own.clone();
            move |_, _, event: &SliderEvent, _| {
                if matches!(event, SliderEvent::Change(_)) {
                    own.set(true);
                }
            }
        })
        .detach();
        Self { steps, usual, slider, own }
    }

    /// What the slider shows.
    fn shown(&self, cx: &App) -> Option<u32> {
        if !self.own.get() {
            return self.usual.flatten();
        }
        self.steps.get(self.slider.read(cx).value().end().round() as usize).copied()
    }

    /// What was chosen.
    fn read(&self, cx: &App) -> Option<u32> {
        self.shown(cx).filter(|_| self.own.get())
    }

    /// Back to the default.
    fn reset(&self) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static {
        let (own, slider, place) = (self.own.clone(), self.slider.clone(), place(&self.steps, self.usual.flatten()));
        move |_, window, cx| {
            own.set(false);
            slider.update(cx, |slider, cx| slider.set_value(place, window, cx));
        }
    }
}

pub struct SizeForm {
    cpus: Choice,
    memory: Choice,
    disk: Choice,
}

impl SizeForm {
    /// `devices` are those that the VMs can be on, and `project` is the size that comes before their default.
    pub fn new<'a>(
        size: Size,
        project: Size,
        devices: impl Iterator<Item = &'a DeviceInfo> + Clone,
        cx: &mut Context<Maisbot>,
    ) -> Self {
        let usual = project.or(common(devices.clone().filter_map(|device| device.usual)));
        Self::with(size, Some(usual), devices, cx)
    }

    /// The default of a device.
    pub fn of_device(device: &DeviceInfo, cx: &mut Context<Maisbot>) -> Self {
        Self::with(device.usual.unwrap_or_default(), None, std::iter::once(device), cx)
    }

    fn with<'a>(
        size: Size,
        usual: Option<Size>,
        devices: impl Iterator<Item = &'a DeviceInfo> + Clone,
        cx: &mut Context<Maisbot>,
    ) -> Self {
        let cpus = devices.clone().filter_map(|device| device.cpus).max().unwrap_or(CPUS).min(Size::MAX_CPUS);
        let memory = devices.filter_map(|device| device.memory).max().unwrap_or(Size::MAX_MEMORY);
        Self {
            cpus: Choice::new(1..=cpus, cpus, size.cpus, usual.map(|usual| usual.cpus), cx),
            memory: Choice::new(MEMORY, memory, size.memory, usual.map(|usual| usual.memory), cx),
            disk: Choice::new(DISK, Size::MAX_DISK, size.disk, usual.map(|usual| usual.disk), cx),
        }
    }

    pub fn read(&self, cx: &App) -> Size {
        Size { cpus: self.cpus.read(cx), memory: self.memory.read(cx), disk: self.disk.read(cx) }
    }

    pub fn render(&self, enabled: bool, language: Language, cx: &App) -> Div {
        let text = |key| language.get(key);
        let (muted, color) = (cx.theme().muted_foreground, cx.theme().primary);
        let line = |key, choice: &Choice, unit: &str| {
            let name = text(key);
            let value = choice.shown(cx).map(|value| format!("{value}{unit}"));
            let (known, own) = (choice.usual.flatten(), choice.own.get());
            // Where the value comes from, and the way back to the default.
            let source = choice.usual.map(|_| {
                let side = div().w(scaled(90.)).flex_none();
                if !own || !enabled {
                    return side.px_2().text_color(muted).child(text(if own { "size_own" } else { "size_default" }));
                }
                let usual = known.map(|usual| format!(" ({usual}{unit})")).unwrap_or_default();
                let reset = Button::new(SharedString::from(format!("{key}-default"))).small().ghost().icon(IconName::Undo2);
                let reset = reset.label(text("size_default")).tooltip(format!("{}{usual}", text("size_reset")));
                side.child(reset.on_click(choice.reset()))
            });
            let slider = Slider::new(&choice.slider).text_color(color).disabled(!enabled).accessibility_label(name.clone());
            h_flex()
                .w_full()
                .h(scaled(30.))
                .gap_4()
                .child(div().w(scaled(120.)).flex_none().child(name))
                .child(div().flex_1().min_w(scaled(80.)).child(slider))
                .child(div().w(scaled(64.)).flex_none().text_right().children(value))
                .children(source)
        };
        v_flex()
            .w_full()
            .max_w(scaled(560.))
            .text_sm()
            .child(line("processors", &self.cpus, ""))
            .child(line("size_memory", &self.memory, " GB"))
            .child(line("disk", &self.disk, " GB"))
    }
}

#[cfg(test)]
mod tests {
    use super::{MEMORY, Size, common, place, steps};

    #[test]
    fn the_chosen_value_is_always_there() {
        assert_eq!(steps(MEMORY, 8, [None, None]), [1, 2, 3, 4, 6, 8]);
        assert_eq!(steps(MEMORY, 8, [Some(5), Some(8)]), [1, 2, 3, 4, 5, 6, 8]);
        assert_eq!(steps(MEMORY, 4, [None, Some(64)]), [1, 2, 3, 4, 64]);
        assert_eq!((place(&[1, 2, 4], Some(4)), place(&[1, 2, 4], None)), (2., 0.));
    }

    #[test]
    fn a_default_is_shown_only_if_all_devices_have_it() {
        let size = |memory| Size { cpus: Some(4), memory: Some(memory), disk: None };
        assert_eq!(common([size(4), size(8)].into_iter()), Size { cpus: Some(4), ..Default::default() });
        assert_eq!((common([size(4)].into_iter()), common([].into_iter())), (size(4), Size::default()));
    }
}

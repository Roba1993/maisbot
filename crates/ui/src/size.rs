//! How large the VMs of a project or a single VM are, chosen with sliders.
use gpui_kit::component::{
    ActiveTheme as _, h_flex,
    slider::{Slider, SliderState},
    v_flex,
};
use gpui_kit::{prelude::*, *};
use maisbot_api::{DeviceInfo, Size};

use crate::{app::Maisbot, look::scaled, text::Language};

const MEMORY: [u32; 16] = [1, 2, 3, 4, 6, 8, 12, 16, 24, 32, 48, 64, 96, 128, 192, 256];
const DISK: [u32; 11] = [10, 20, 30, 50, 75, 100, 150, 200, 300, 500, 1000];
/// As long as no device is there that could say more.
const CPUS: u32 = 16;

/// The first place of each slider leaves the choice to the device.
struct Choice {
    steps: Vec<u32>,
    slider: Entity<SliderState>,
}

/// What can be chosen, always with the value that is chosen now.
fn steps(all: impl IntoIterator<Item = u32>, most: u32, now: Option<u32>) -> Vec<u32> {
    let mut steps: Vec<_> = all.into_iter().filter(|step| *step <= most).chain(now).collect();
    steps.sort_unstable();
    steps.dedup();
    steps
}

impl Choice {
    fn new(steps: Vec<u32>, now: Option<u32>, cx: &mut Context<Maisbot>) -> Self {
        let place = now.and_then(|now| steps.iter().position(|step| *step == now)).map_or(0, |ix| ix + 1);
        let most = steps.len() as f32;
        let slider = cx.new(|_| SliderState::new().min(0.).max(most).step(1.).default_value(place as f32));
        cx.observe(&slider, |_, _, cx| cx.notify()).detach();
        Self { steps, slider }
    }

    fn read(&self, cx: &App) -> Option<u32> {
        let place = self.slider.read(cx).value().end().round() as usize;
        self.steps.get(place.checked_sub(1)?).copied()
    }
}

pub struct SizeForm {
    cpus: Choice,
    memory: Choice,
    disk: Choice,
}

impl SizeForm {
    /// `devices` are those that the VMs can be on.
    pub fn new<'a>(size: Size, devices: impl Iterator<Item = &'a DeviceInfo> + Clone, cx: &mut Context<Maisbot>) -> Self {
        let cpus = devices.clone().filter_map(|device| device.cpus).max().unwrap_or(CPUS).min(Size::MAX_CPUS);
        let memory = devices.filter_map(|device| device.memory).max().unwrap_or(Size::MAX_MEMORY);
        Self {
            cpus: Choice::new(steps(1..=cpus, cpus, size.cpus), size.cpus, cx),
            memory: Choice::new(steps(MEMORY, memory, size.memory), size.memory, cx),
            disk: Choice::new(steps(DISK, Size::MAX_DISK, size.disk), size.disk, cx),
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
            let value = choice.read(cx).map_or_else(|| text("size_automatic"), |value| format!("{value}{unit}").into());
            let slider = Slider::new(&choice.slider).text_color(color).disabled(!enabled).accessibility_label(name.clone());
            h_flex()
                .w_full()
                .h(scaled(30.))
                .gap_4()
                .child(div().w(scaled(120.)).flex_none().child(name))
                .child(div().flex_1().min_w(scaled(80.)).child(slider))
                .child(div().w(scaled(90.)).flex_none().text_right().text_color(muted).child(value))
        };
        v_flex()
            .w_full()
            .max_w(scaled(520.))
            .text_sm()
            .child(line("processors", &self.cpus, ""))
            .child(line("size_memory", &self.memory, " GB"))
            .child(line("disk", &self.disk, " GB"))
    }
}

#[cfg(test)]
mod tests {
    use super::{MEMORY, steps};

    #[test]
    fn the_chosen_value_is_always_there() {
        assert_eq!(steps(MEMORY, 8, None), [1, 2, 3, 4, 6, 8]);
        assert_eq!(steps(MEMORY, 8, Some(5)), [1, 2, 3, 4, 5, 6, 8]);
        assert_eq!(steps(MEMORY, 4, Some(64)), [1, 2, 3, 4, 64]);
    }
}

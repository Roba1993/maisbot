//! The mascot celebrates the turn of the year on the page for a new chat.
use std::{f32::consts::TAU, time::Duration};

use gpui_kit::{prelude::*, *};

use crate::{logo, look::scaled, platform};

const WIDTH: f32 = 420.;
const HEIGHT: f32 = 190.;
/// After this time all rockets start again.
const ROUND: Duration = Duration::from_secs(9);
/// Parts of a round that a rocket needs to rise, and to burn out after that.
const RISE: f32 = 0.09;
const BURN: f32 = 0.26;
const SPARKS: usize = 18;

struct Rocket {
    /// Between 0 and 1: when it starts, and where it bursts.
    start: f32,
    x: f32,
    y: f32,
    size: f32,
    color: u32,
}

const fn rocket(start: f32, x: f32, y: f32, size: f32, color: u32) -> Rocket {
    Rocket { start, x, y, size, color }
}

/// At the start of a round the first two are open. That is the picture without motion.
static ROCKETS: [Rocket; 7] = [
    rocket(0.84, 0.17, 0.30, 46., 0xff7a59),
    rocket(0.82, 0.84, 0.36, 40., 0x3fa66b),
    rocket(0.12, 0.76, 0.20, 34., 0xffcb3d),
    rocket(0.25, 0.25, 0.46, 38., 0x4d9de0),
    rocket(0.40, 0.90, 0.24, 44., 0xd0679d),
    rocket(0.52, 0.10, 0.22, 36., 0xffcb3d),
    rocket(0.66, 0.70, 0.44, 32., 0x4d9de0),
];

/// From two days before New Year's Eve until three days after it.
fn is_time((month, day): (u8, u8)) -> bool {
    matches!((month, day), (12, 29..) | (1, ..=3))
}

/// Position in the rocket's own time: below 0 it rises, up to 1 it burns.
fn phase(rocket: &Rocket, time: f32) -> Option<f32> {
    let since = (time - rocket.start).rem_euclid(1.);
    if since < RISE { Some(since / RISE - 1.) } else { Some((since - RISE) / BURN).filter(|burnt| *burnt <= 1.) }
}

fn dot(at: Point<Pixels>, size: f32, color: Hsla, window: &mut Window) {
    let half = px(size / 2.);
    let bounds = Bounds::new(point(at.x - half, at.y - half), gpui_kit::size(px(size), px(size)));
    window.paint_quad(fill(bounds, color).corner_radii(half));
}

fn fireworks(time: f32) -> impl IntoElement {
    let paint = move |bounds: Bounds<Pixels>, (), window: &mut Window, _: &mut App| {
        for rocket in &ROCKETS {
            let Some(phase) = phase(rocket, time) else { continue };
            let color: Hsla = rgb(rocket.color).into();
            let burst = point(bounds.left() + bounds.size.width * rocket.x, bounds.top() + bounds.size.height * rocket.y);
            if phase < 0. {
                let below = bounds.bottom() - burst.y;
                for tail in 0..5 {
                    let late = (phase + 1. - tail as f32 * 0.05).max(0.);
                    // Slower towards the top.
                    let height = below * (1. - (1. - late).powi(2));
                    dot(
                        point(burst.x, bounds.bottom() - height),
                        3. - tail as f32 * 0.4,
                        color.opacity(0.9 - tail as f32 * 0.18),
                        window,
                    );
                }
                continue;
            }
            let far = rocket.size * (1. - (1. - phase).powi(3));
            for spark in 0..SPARKS {
                let angle = spark as f32 / SPARKS as f32 * TAU;
                let far = if spark % 2 == 0 { far } else { far * 0.62 };
                let fall = 26. * phase * phase;
                let at = point(burst.x + px(angle.cos() * far), burst.y + px(angle.sin() * far + fall));
                dot(at, 5. * (1. - phase * 0.5), color.opacity(1. - phase.powi(4)), window);
            }
        }
    };
    canvas(|_, _, _| (), paint).absolute().size_full()
}

/// The logo for the page of a new chat, on most days without anything around it.
pub fn mascot(cx: &App) -> AnyElement {
    if !is_time(platform::today()) {
        return logo::large(cx).into_any_element();
    }
    let figure = div().relative().child(logo::large(cx)).child(logo::hat(cx).absolute().top(px(-29.)).left(px(23.)));
    let round = || Animation::new(ROUND).repeat_synced().with_max_fps(30.);
    let hop = |time: f32| (time * TAU * 6.).sin().abs() * 5.;
    let place = div().absolute().w_full().flex().justify_center().child(figure);
    div()
        .relative()
        .w(scaled(WIDTH))
        .max_w_full()
        .h(px(HEIGHT))
        .child(div().absolute().size_full().with_animation("fireworks", round(), |sky, time| sky.child(fireworks(time))))
        .child(place.with_animation("hop", round(), move |place, time| place.bottom(px(hop(time)))))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::{ROCKETS, is_time, phase};

    #[test]
    fn it_lasts_from_two_days_before_to_three_days_after() {
        let days = [(12, 28), (12, 29), (12, 31), (1, 1), (1, 3), (1, 4), (7, 1)];
        assert_eq!(days.map(is_time), [false, true, true, true, true, false, false]);
    }

    #[test]
    fn something_burns_in_the_picture_without_motion() {
        assert!(ROCKETS.iter().any(|rocket| phase(rocket, 0.).is_some_and(|phase| (0. ..0.7).contains(&phase))));
    }
}

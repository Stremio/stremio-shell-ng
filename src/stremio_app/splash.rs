use crate::stremio_app::constants::{WINDOW_MIN_HEIGHT, WINDOW_MIN_WIDTH};
use native_windows_derive::NwgPartial;
use native_windows_gui as nwg;
use std::{
    cell::RefCell,
    f32::consts::{FRAC_1_SQRT_2, PI},
    mem, ptr,
    rc::Rc,
    time::Instant,
};
use winapi::{
    shared::windef::{HGDIOBJ, HWND, POINT, RECT},
    um::{
        wingdi::{
            CombineRgn, CreatePolygonRgn, CreateRectRgn, CreateSolidBrush, DeleteObject,
            SetDIBitsToDevice, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, RGB, RGN_DIFF,
            WINDING,
        },
        winuser::{
            BeginPaint, EndPaint, FillRect, GetClientRect, GetDpiForWindow, InvalidateRect,
            KillTimer, SetTimer, SetWindowRgn, ShowWindow, PAINTSTRUCT, SW_HIDE, WM_ERASEBKGND,
            WM_PAINT, WM_TIMER,
        },
    },
};

const HANDLER_ID: usize = 0x10010;
const TIMER_ID: usize = 1;
const FRAME_MS: u32 = 15;

const BG: [f32; 3] = [27., 17., 38.];
const TRACK: [f32; 3] = [52., 40., 72.];
const WHITE: [f32; 3] = [255.; 3];
const LOGO_TOP: [f32; 3] = [132., 96., 250.];
const LOGO_BOTTOM: [f32; 3] = [22., 88., 226.];
/// Distance from the logo centre to a corner of the diamond at 100% scaling, in pixels.
const LOGO_SIZE: f32 = 118.;
/// Corner radius of the diamond, in logo units (1.0 = centre to corner).
const CORNER: f32 = 0.17;
/// Half of the animated square, in logo units.
const REGION: f32 = 1.75;
/// Gap between the logo and the track the loading line runs on.
const TRACK_GAP: f32 = 0.17;
/// Length of the track in logo units.
const TRACK_LENGTH: f32 = 6.6;
const PLAY: [[f32; 2]; 3] = [[-0.2, -0.31], [0.33, 0.], [-0.2, 0.31]];

// Timeline, in seconds.
/// The loading line starts here.
const LOADING: f32 = 1.3;
/// Only the loading line moves after this.
const SETTLED: f32 = 1.75;
/// The finish doesn't start before the logo has come together.
const EARLIEST_FINISH: f32 = 1.2;
/// Length of the finish: the line closes the track, the play button sinks and the app opens up.
const FINISH: f32 = 0.9;

#[derive(Default, NwgPartial)]
pub struct SplashImage {
    #[nwg_layout(margin: [0, 0, 0, 0], spacing: 0, min_size: [WINDOW_MIN_WIDTH as u32, WINDOW_MIN_HEIGHT as u32])]
    grid: nwg::GridLayout,
    #[nwg_control(background_color: Some(Self::BG_COLOR))]
    #[nwg_layout_item(layout: grid, col: 0, row: 0)]
    splash: nwg::ImageFrame,
    animation: Rc<RefCell<Animation>>,
    paint_handler: RefCell<Option<nwg::RawEventHandler>>,
}

impl SplashImage {
    const BG_COLOR: [u8; 3] = [27, 17, 38];

    /// Paints the animated splash instead of the static control and starts the animation.
    pub fn start(&self) {
        let animation = self.animation.clone();
        let handler = nwg::bind_raw_event_handler(
            &self.splash.handle,
            HANDLER_ID,
            move |hwnd, msg, w, _l| match msg {
                WM_ERASEBKGND => Some(1),
                WM_TIMER if w == TIMER_ID => {
                    if let Ok(mut animation) = animation.try_borrow_mut() {
                        if animation.tick(hwnd) {
                            // The finish is over and the app is fully uncovered.
                            *animation = Animation::default();
                            unsafe {
                                KillTimer(hwnd, TIMER_ID);
                                ShowWindow(hwnd, SW_HIDE);
                                SetWindowRgn(hwnd, ptr::null_mut(), 0);
                            }
                            return Some(0);
                        }
                    }
                    unsafe { InvalidateRect(hwnd, ptr::null(), 0) };
                    Some(0)
                }
                WM_PAINT => {
                    if let Ok(mut animation) = animation.try_borrow_mut() {
                        animation.paint(hwnd);
                    }
                    Some(0)
                }
                _ => None,
            },
        );
        *self.paint_handler.borrow_mut() = handler.ok();
        if self.visible() {
            self.set_timer(true);
        }
    }
    pub fn visible(&self) -> bool {
        self.splash.visible()
    }
    /// Plays the finish, which uncovers the app, and then hides the splash.
    pub fn finish(&self) {
        if self.paint_handler.borrow().is_none() || !self.visible() {
            self.hide();
            return;
        }
        let mut animation = self.animation.borrow_mut();
        if animation.finish.is_none() {
            animation.finish = Some(Instant::now());
        }
    }
    pub fn hide(&self) {
        self.set_timer(false);
        self.splash.set_visible(false);
        self.reset();
    }
    pub fn show(&self) {
        self.reset();
        self.splash.set_visible(true);
        self.set_timer(true);
    }
    fn reset(&self) {
        // Frees the frame buffers and removes the cut-out left by an interrupted finish.
        *self.animation.borrow_mut() = Animation::default();
        if let Some(hwnd) = self.splash.handle.hwnd() {
            unsafe { SetWindowRgn(hwnd, ptr::null_mut(), 1) };
        }
    }
    fn set_timer(&self, enabled: bool) {
        if self.paint_handler.borrow().is_none() {
            return;
        }
        if let Some(hwnd) = self.splash.handle.hwnd() {
            unsafe {
                if enabled {
                    SetTimer(hwnd, TIMER_ID, FRAME_MS, None);
                } else {
                    KillTimer(hwnd, TIMER_ID);
                }
            }
        }
    }
}

#[derive(Default)]
struct Animation {
    started: Option<Instant>,
    finish: Option<Instant>,
    /// The moment the current frame shows, so the cut-out and the drawing always match.
    frame_time: Option<Instant>,
    layer: Option<Layer>,
    frame: Vec<u32>,
}

/// Where the animation is at one moment.
struct State {
    time: f32,
    /// How far the loading line has closed around the track.
    close: f32,
    /// Scale of the logo while it gets ready to open.
    squeeze: f32,
    /// Scale of the play button while it sinks into the logo.
    sink: f32,
    /// How far the app has opened up, 0..1.
    open: f32,
    /// Size of the cut-out the app shows through, in logo units.
    hole: f32,
    done: bool,
}

impl State {
    fn running(time: f32) -> Self {
        State {
            time,
            close: 0.,
            squeeze: 1.,
            sink: 1.,
            open: 0.,
            hole: 0.,
            done: false,
        }
    }
}

impl Animation {
    fn state(&mut self, client: &RECT, length: f32) -> State {
        let now = self.frame_time.unwrap_or_else(Instant::now);
        let started = *self.started.get_or_insert(now);
        let time = now.duration_since(started).as_secs_f32();
        let elapsed = self
            .finish
            .map(|at| {
                time - at
                    .duration_since(started)
                    .as_secs_f32()
                    .max(EARLIEST_FINISH)
            })
            .filter(|&elapsed| elapsed >= 0.);
        let elapsed = match elapsed {
            Some(elapsed) => elapsed,
            None => return State::running(time),
        };
        let open = phase(elapsed, 0.36, FINISH);
        // Big enough to uncover the corners of the window.
        let largest = (client.right + client.bottom) as f32 / 2. / length + 0.5;
        State {
            time,
            close: ease_in_out(phase(elapsed, 0., 0.28)),
            squeeze: 1. - 0.07 * ease_in_out(phase(elapsed, 0.2, 0.38)),
            sink: 1. - ease_in_out(phase(elapsed, 0.12, 0.38)),
            open,
            hole: largest * open.powf(2.6),
            done: elapsed >= FINISH,
        }
    }

    /// Grows the cut-out during the finish. Returns true once the finish is over.
    fn tick(&mut self, hwnd: HWND) -> bool {
        self.frame_time = Some(Instant::now());
        if self.finish.is_none() {
            return false;
        }
        let length = match &self.layer {
            Some(layer) => layer.length,
            None => return false,
        };
        let client = client_rect(hwnd);
        let state = self.state(&client, length);
        if state.done {
            return true;
        }
        if state.hole > 0. {
            let points = diamond_outline(
                client.right as f32 / 2.,
                client.bottom as f32 / 2.,
                state.hole * length,
            );
            unsafe {
                let region = CreateRectRgn(0, 0, client.right, client.bottom);
                let hole = CreatePolygonRgn(points.as_ptr(), points.len() as i32, WINDING);
                CombineRgn(region, region, hole, RGN_DIFF);
                DeleteObject(hole as HGDIOBJ);
                // The window owns the region from here on.
                SetWindowRgn(hwnd, region, 1);
            }
        }
        false
    }

    fn paint(&mut self, hwnd: HWND) {
        let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96);
        let stale = match &self.layer {
            Some(layer) => layer.dpi != dpi,
            None => true,
        };
        if stale {
            self.layer = Some(Layer::new(dpi));
        }
        let client = client_rect(hwnd);
        let length = self.layer.as_ref().expect("splash layer").length;
        let state = self.state(&client, length);
        let layer = self.layer.as_ref().expect("splash layer");

        let (x, y, width, height) = if state.open > 0. {
            let (width, height) = (client.right.max(1), client.bottom.max(1));
            layer.render_finish(&state, width as usize, height as usize, &mut self.frame);
            (0, 0, width, height)
        } else {
            layer.render(&state, &mut self.frame);
            let side = layer.side as i32;
            let (x, y) = ((client.right - side) / 2, (client.bottom - side) / 2);
            (x, y, side, side)
        };
        unsafe {
            let mut paint: PAINTSTRUCT = mem::zeroed();
            let hdc = BeginPaint(hwnd, &mut paint);

            // Plain background around the animated square.
            let brush = CreateSolidBrush(RGB(BG[0] as u8, BG[1] as u8, BG[2] as u8));
            let around = [
                rect(0, 0, client.right, y),
                rect(0, y + height, client.right, client.bottom),
                rect(0, y, x, y + height),
                rect(x + width, y, client.right, y + height),
            ];
            for area in around.iter() {
                FillRect(hdc, area, brush);
            }
            DeleteObject(brush as HGDIOBJ);

            let mut info: BITMAPINFO = mem::zeroed();
            info.bmiHeader.biSize = mem::size_of::<BITMAPINFOHEADER>() as u32;
            info.bmiHeader.biWidth = width;
            info.bmiHeader.biHeight = -height;
            info.bmiHeader.biPlanes = 1;
            info.bmiHeader.biBitCount = 32;
            info.bmiHeader.biCompression = BI_RGB;
            SetDIBitsToDevice(
                hdc,
                x,
                y,
                width as u32,
                height as u32,
                0,
                0,
                0,
                height as u32,
                self.frame.as_ptr() as *const _,
                &info,
                DIB_RGB_COLORS,
            );
            EndPaint(hwnd, &paint);
        }
    }
}

/// A pixel of the track the loading line runs on.
struct TrackPixel {
    index: usize,
    /// Position around the track, 0..1 clockwise from the top corner.
    along: f32,
    cover: f32,
    color: [f32; 3],
}

struct Layer {
    dpi: u32,
    side: usize,
    length: f32,
    /// The logo once the intro is over, without the loading line.
    settled: Vec<u32>,
    track: Vec<TrackPixel>,
}

impl Layer {
    fn new(dpi: u32) -> Self {
        let length = LOGO_SIZE * dpi as f32 / 96.;
        let side = (REGION * length).ceil() as usize * 2;
        let mut layer = Layer {
            dpi,
            side,
            length,
            settled: Vec::new(),
            track: Vec::new(),
        };
        let settled = State::running(SETTLED);
        let mut frame = Vec::with_capacity(side * side);
        let mut track = Vec::new();
        for index in 0..side * side {
            let (x, y) = layer.position(index);
            frame.push(pack(layer.pixel(x, y, &settled, false)));
            let cover = layer.track_cover(x, y, 1.);
            if cover > 0. {
                track.push(TrackPixel {
                    index,
                    along: along(x, y),
                    cover,
                    color: logo_color(y),
                });
            }
        }
        layer.settled = frame;
        layer.track = track;
        layer
    }

    fn position(&self, index: usize) -> (f32, f32) {
        let half = self.side as f32 / 2.;
        (
            ((index % self.side) as f32 + 0.5 - half) / self.length,
            ((index / self.side) as f32 + 0.5 - half) / self.length,
        )
    }

    /// How much of a pixel a shape covers, from the signed distance to its edge in logo units.
    fn cover(&self, distance: f32) -> f32 {
        unit(0.5 - distance * self.length)
    }

    /// How much of a pixel the track covers, around a logo scaled by `scale`.
    fn track_cover(&self, x: f32, y: f32, scale: f32) -> f32 {
        let distance = diamond(x / scale, y / scale, CORNER) * scale;
        self.cover((distance - TRACK_GAP).abs() - 1.3 / self.length)
    }

    fn render(&self, state: &State, frame: &mut Vec<u32>) {
        frame.resize(self.side * self.side, 0);
        if state.time < SETTLED || state.close > 0. {
            for (index, out) in frame.iter_mut().enumerate() {
                let (x, y) = self.position(index);
                *out = pack(self.pixel(x, y, state, true));
            }
            return;
        }
        // Once settled, only the loading line changes.
        frame.copy_from_slice(&self.settled);
        for pixel in self.track.iter() {
            let line = loading_line(state.time, pixel.along, 0., self.length);
            if line > 0. {
                let mut color = unpack(frame[pixel.index]);
                blend(&mut color, pixel.color, pixel.cover * line);
                frame[pixel.index] = pack(color);
            }
        }
    }

    /// The whole window while the app opens up through the logo.
    fn render_finish(&self, state: &State, width: usize, height: usize, frame: &mut Vec<u32>) {
        frame.resize(width * height, 0);
        let outer = state.squeeze.max(state.hole + 0.1);
        let track = 1. - smoothstep(0., 0.6, state.open);
        let background = pack(BG);
        for (index, out) in frame.iter_mut().enumerate() {
            let x = ((index % width) as f32 + 0.5 - width as f32 / 2.) / self.length;
            let y = ((index / width) as f32 + 0.5 - height as f32 / 2.) / self.length;
            // Pixels inside the cut-out are never shown, and pixels well outside the logo
            // and its track are plain background.
            let rough = (x.abs() + y.abs()) * FRAC_1_SQRT_2;
            if rough < state.hole * (FRAC_1_SQRT_2 - 0.15)
                || rough > outer * FRAC_1_SQRT_2 + TRACK_GAP + 0.1
            {
                *out = background;
                continue;
            }
            let mut color = BG;
            if track > 0. {
                blend(
                    &mut color,
                    logo_color(y),
                    self.track_cover(x, y, outer) * track,
                );
            }
            let rim = self.cover(diamond(x / outer, y / outer, CORNER) * outer);
            blend(&mut color, logo_color(y / outer), rim);
            *out = pack(color);
        }
    }

    /// One pixel of the splash before the app starts to show through.
    fn pixel(&self, x: f32, y: f32, state: &State, with_line: bool) -> [f32; 3] {
        let time = state.time;
        let pressing = phase(time, 1.05, 1.45);
        let press = (pressing * PI).sin() * (1. - pressing * 0.4);
        let mut color = BG;

        if time >= LOADING {
            let cover = self.track_cover(x, y, state.squeeze) * ease_out((time - LOADING) / 0.4);
            if cover > 0. {
                blend(&mut color, TRACK, cover);
                if with_line {
                    let line = loading_line(time, along(x, y), state.close, self.length);
                    blend(&mut color, logo_color(y), cover * line);
                }
            }
        }

        // Three layers spin in behind the play button and merge into the logo.
        for layer in (0..3).rev() {
            let delay = 0.12 + 0.07 * layer as f32;
            let merged = ease_out_quint(phase(time, delay, delay + 0.9));
            let opacity = unit(merged * 4.)
                * match layer {
                    0 => 1.,
                    1 => 0.62 * (1. - smoothstep(0.75, 1., merged)),
                    _ => 0.4 * (1. - smoothstep(0.55, 0.9, merged)),
                };
            if opacity <= 0. {
                continue;
            }
            let mut size = spring(time - 0.12) * mix(1. + 0.3 * layer as f32, 1., merged);
            if layer == 0 {
                size *= (1. - 0.05 * press) * state.squeeze;
            }
            if size < 0.01 {
                continue;
            }
            let (sin, cos) = mix(PI * 0.75, 0., merged).sin_cos();
            let (rx, ry) = ((x * cos - y * sin) / size, (x * sin + y * cos) / size);
            let distance = diamond(rx, ry, mix(0.34, CORNER, merged)) * size;
            blend(&mut color, logo_color(ry), self.cover(distance) * opacity);
        }

        let play =
            ease_out_back(phase(time, 0., 0.32)) * (1. - 0.05 * press) * state.squeeze * state.sink;
        if play > 0.01 {
            let distance = (triangle((x - 0.05 * press) / play, y / play) - 0.045) * play;
            blend(&mut color, WHITE, self.cover(distance));
        }
        color
    }
}

/// How much the loading line covers the point `along` the track at `time`. The head and tail
/// chase each other while the whole line turns; `close` runs it all the way round.
fn loading_line(time: f32, along: f32, close: f32, length: f32) -> f32 {
    let elapsed = (time - LOADING).max(0.);
    let cycle = 1.5;
    let round = (elapsed / cycle).floor();
    let progress = (elapsed % cycle) / cycle;
    let base = round * 0.62 + elapsed * 0.12;
    let head = base + 0.06 + ease_in_out(progress / 0.6) * 0.62;
    let tail = base + ease_in_out((progress - 0.35) / 0.65) * 0.62;
    let offset = (along - tail).rem_euclid(1.);
    let span = mix(head - tail, 1.001, close);
    if offset >= span {
        0.
    } else if close > 0.98 {
        1.
    } else {
        // Soft ends, two pixels long.
        unit(offset.min(span - offset) * TRACK_LENGTH * length / 2.)
    }
}

/// Position of a point around the diamond, 0..1 clockwise from the top corner.
fn along(x: f32, y: f32) -> f32 {
    let side = x.abs() / (x.abs() + y.abs() + 1e-9);
    let quarter = match (x >= 0., y > 0.) {
        (true, false) => side,
        (true, true) => 2. - side,
        (false, true) => 2. + side,
        (false, false) => 4. - side,
    };
    quarter / 4.
}

/// Outline of the rounded diamond centred on (x, y), `size` pixels from the centre to a corner.
fn diamond_outline(x: f32, y: f32, size: f32) -> Vec<POINT> {
    let half = (FRAC_1_SQRT_2 - CORNER) * size;
    let radius = CORNER * size;
    let corners = [(half, half), (-half, half), (-half, -half), (half, -half)];
    let mut points = Vec::with_capacity(corners.len() * 7);
    for (corner, &(a, b)) in corners.iter().enumerate() {
        for step in 0..7 {
            let angle = (corner as f32 + step as f32 / 6.) * PI / 2.;
            let (sin, cos) = angle.sin_cos();
            let (a, b) = (a + radius * cos, b + radius * sin);
            points.push(POINT {
                x: (x + (a - b) * FRAC_1_SQRT_2).round() as i32,
                y: (y + (a + b) * FRAC_1_SQRT_2).round() as i32,
            });
        }
    }
    points
}

/// Signed distance to the rounded diamond, in logo units.
fn diamond(x: f32, y: f32, corner: f32) -> f32 {
    let a = ((x + y) * FRAC_1_SQRT_2).abs();
    let b = ((y - x) * FRAC_1_SQRT_2).abs();
    let half = FRAC_1_SQRT_2 - corner;
    let (qa, qb) = (a - half, b - half);
    (qa.max(0.).powi(2) + qb.max(0.).powi(2)).sqrt() + qa.max(qb).min(0.) - corner
}

/// Signed distance to the play triangle, in logo units.
fn triangle(x: f32, y: f32) -> f32 {
    let mut distance = f32::MAX;
    let mut inside = 0;
    for (i, &[x0, y0]) in PLAY.iter().enumerate() {
        let [x1, y1] = PLAY[(i + 1) % PLAY.len()];
        let (ex, ey) = (x1 - x0, y1 - y0);
        let (vx, vy) = (x - x0, y - y0);
        let t = unit((vx * ex + vy * ey) / (ex * ex + ey * ey));
        let (qx, qy) = (vx - ex * t, vy - ey * t);
        distance = distance.min(qx * qx + qy * qy);
        if vx * ey - vy * ex < 0. {
            inside += 1;
        }
    }
    if inside == PLAY.len() {
        -distance.sqrt()
    } else {
        distance.sqrt()
    }
}

fn client_rect(hwnd: HWND) -> RECT {
    let mut client = rect(0, 0, 0, 0);
    unsafe { GetClientRect(hwnd, &mut client) };
    client
}

fn rect(left: i32, top: i32, right: i32, bottom: i32) -> RECT {
    RECT {
        left,
        top,
        right,
        bottom,
    }
}

fn logo_color(y: f32) -> [f32; 3] {
    let amount = unit((y + 0.95) / 1.9);
    [
        mix(LOGO_TOP[0], LOGO_BOTTOM[0], amount),
        mix(LOGO_TOP[1], LOGO_BOTTOM[1], amount),
        mix(LOGO_TOP[2], LOGO_BOTTOM[2], amount),
    ]
}

fn blend(color: &mut [f32; 3], target: [f32; 3], amount: f32) {
    for (value, target) in color.iter_mut().zip(target.iter()) {
        *value = mix(*value, *target, amount);
    }
}

fn pack(color: [f32; 3]) -> u32 {
    let channel = |value: f32| value.clamp(0., 255.) as u32;
    (channel(color[0]) << 16) | (channel(color[1]) << 8) | channel(color[2])
}

fn unpack(color: u32) -> [f32; 3] {
    [
        ((color >> 16) & 0xff) as f32,
        ((color >> 8) & 0xff) as f32,
        (color & 0xff) as f32,
    ]
}

fn phase(time: f32, from: f32, to: f32) -> f32 {
    unit((time - from) / (to - from))
}

fn unit(value: f32) -> f32 {
    value.clamp(0., 1.)
}

fn mix(from: f32, to: f32, amount: f32) -> f32 {
    from + (to - from) * amount
}

fn smoothstep(from: f32, to: f32, value: f32) -> f32 {
    let t = phase(value, from, to);
    t * t * (3. - 2. * t)
}

fn ease_out(value: f32) -> f32 {
    1. - (1. - unit(value)).powi(3)
}

fn ease_out_quint(value: f32) -> f32 {
    1. - (1. - unit(value)).powi(5)
}

fn ease_in_out(value: f32) -> f32 {
    let t = unit(value);
    if t < 0.5 {
        4. * t * t * t
    } else {
        1. - (-2. * t + 2.).powi(3) / 2.
    }
}

fn ease_out_back(value: f32) -> f32 {
    let t = unit(value) - 1.;
    1. + 2.8 * t.powi(3) + 1.8 * t.powi(2)
}

/// Settles from 0 to 1 with a small wobble.
fn spring(time: f32) -> f32 {
    let t = time.max(0.);
    1. - (-7. * t).exp() * (1. + 7. * t) + 0.06 * (-4. * t).exp() * (10. * t).sin()
}

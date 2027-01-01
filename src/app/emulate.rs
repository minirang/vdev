//! 느린 네트워크와 다른 기기 흉내, 그리고 `:`로 켜고 끄는 설정.

use super::*;

#[derive(Clone, Debug, PartialEq)]
pub struct Speed {
    pub name: &'static str,
    pub latency: f64,
    /// 초당 바이트. 오프라인이면 0.
    pub bytes: f64,
}

/// DevTools와 같은 값.
const SPEEDS: [Speed; 4] = [
    Speed { name: "offline", latency: 0.0, bytes: 0.0 },
    Speed { name: "3g", latency: 2000.0, bytes: 50_000.0 },
    Speed { name: "slow4g", latency: 562.5, bytes: 180_000.0 },
    Speed { name: "4g", latency: 165.0, bytes: 1_012_500.0 },
];

#[derive(Clone, Debug, PartialEq)]
pub struct Device {
    pub name: String,
    pub width: u32,
    pub height: u32,
    pub scale: f64,
    /// 터치 화면인지.
    pub mobile: bool,
}

fn device(name: &str) -> Option<Device> {
    let make = |width, height, scale, mobile| Device { name: name.into(), width, height, scale, mobile };
    match name {
        "mobile" => Some(make(390, 844, 3.0, true)),
        "tablet" => Some(make(820, 1180, 2.0, true)),
        _ => {
            let (width, height) = name.split_once('x')?;
            let side = |s: &str| s.parse().ok().filter(|n| (50..=10_000).contains(n));
            Some(make(side(width)?, side(height)?, 0.0, false))
        }
    }
}

impl App {
    pub(super) fn run_setting(&mut self, name: &str, argument: &str) -> Vec<Effect> {
        if self.target.is_none() {
            self.error("연결된 탭이 없습니다. :tabs로 탭을 고르세요");
            return vec![];
        }
        match (name, argument) {
            ("shot" | "shot!", "") => self.error("파일 이름을 입력하세요. 예: :shot page.png"),
            ("shot" | "shot!", path) => {
                return vec![Effect::Screenshot { path: path.into(), force: name == "shot!" }];
            }
            ("breakpoints", "on" | "off") => {
                self.debugger.off = argument == "off";
                self.notice(if self.debugger.off {
                    "모든 중단점을 껐습니다"
                } else {
                    "중단점을 켰습니다"
                });
                return vec![Effect::EnableBreakpoints(!self.debugger.off)];
            }
            ("breakpoints", _) => self.error(":breakpoints off나 :breakpoints on으로 입력하세요"),
            ("catch", "on" | "all" | "off") => {
                (self.pause_on, self.status) = match argument {
                    "on" => ("uncaught", "처리하지 않은 예외에서 멈춥니다".into()),
                    "all" => ("all", "모든 예외에서 멈춥니다".into()),
                    _ => ("none", "예외에서 멈추지 않습니다".into()),
                };
                return vec![Effect::PauseOnExceptions(self.pause_on)];
            }
            ("catch", _) => self.error(":catch on, :catch all, :catch off 중에서 입력하세요"),
            ("throttle", "off") => {
                self.speed = None;
                self.notice("네트워크 속도를 되돌렸습니다");
                return vec![Effect::Throttle(None)];
            }
            ("throttle", _) => match SPEEDS.into_iter().find(|s| s.name == argument) {
                Some(speed) => {
                    self.notice(format!("네트워크를 {}로 흉내 냅니다. :throttle off로 되돌리기", speed.name));
                    self.speed = Some(speed.clone());
                    return vec![Effect::Throttle(Some(speed))];
                }
                None => self.error(":throttle 뒤에 offline, 3g, slow4g, 4g, off 중에서 입력하세요"),
            },
            (_, "off") => {
                self.device = None;
                self.notice("화면 크기를 되돌렸습니다");
                return vec![Effect::Emulate(None)];
            }
            _ => match device(argument) {
                Some(device) => {
                    let (width, height) = (device.width, device.height);
                    self.notice(format!("화면을 {width}×{height}로 바꿨습니다. :device off로 되돌리기"));
                    self.device = Some(device.clone());
                    return vec![Effect::Emulate(Some(device))];
                }
                None => self.error(":device 뒤에 mobile, tablet, 800x600 같은 크기, off 중에서 입력하세요"),
            },
        }
        vec![]
    }

    /// 켜 둔 것들. 위쪽 줄에 늘 보여서, 페이지가 왜 이상한지 잊지 않게 한다.
    pub fn badges(&self) -> Vec<String> {
        let mut badges = Vec::new();
        if let Some(frame) = self.debugger.paused().and_then(|p| p.frames.first()) {
            badges.push(format!("멈춤 {}", self.debugger.place(frame)));
        }
        if !self.intercept.held.is_empty() {
            badges.push(format!("멈춘 요청 {}", self.intercept.held.len()));
        }
        if self.intercept.active() > 0 {
            badges.push(format!("규칙 {}", self.intercept.active()));
        }
        badges.extend(self.speed.as_ref().map(|s| s.name.into()));
        badges.extend(self.device.as_ref().map(|d| d.name.clone()));
        badges
    }

    /// 탭을 바꿔도 설정은 이어진다.
    pub(super) fn restore_settings(&mut self) -> Vec<Effect> {
        let mut effects = self.restore_breakpoints();
        if self.pause_on != "none" {
            effects.push(Effect::PauseOnExceptions(self.pause_on));
        }
        if self.intercept.active() > 0 {
            effects.push(self.sync_rules());
        }
        effects.extend(self.speed.clone().map(|s| Effect::Throttle(Some(s))));
        effects.extend(self.device.clone().map(|d| Effect::Emulate(Some(d))));
        effects
    }
}

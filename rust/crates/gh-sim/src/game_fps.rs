//! `gh-sim game-fps`: counts the pictures the real game shows, without touching it.

use gh_app::state::WINDOW_TITLES;
use gh_win32::capture::WindowFinder;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use windows::Foundation::{TimeSpan, TypedEventHandler};
use windows::Graphics::Capture::{Direct3D11CaptureFramePool, GraphicsCaptureItem};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Win32::Foundation::{HMODULE, HWND};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION, D3D11CreateDevice,
};
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::System::WinRT::Direct3D11::CreateDirect3D11DeviceFromDXGIDevice;
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize};
use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;
use windows::core::{Interface, Ref, factory};

/// Frame statistics from the times (100 ns units) at which the game's window got a new picture.
fn stats(times: &[i64]) -> Option<Value> {
    let mut gaps: Vec<f64> = times.windows(2).map(|w| (w[1] - w[0]) as f64 / 1e4).filter(|g| *g > 0.0).collect();
    if gaps.len() < 10 {
        return None;
    }
    let total: f64 = gaps.iter().sum();
    gaps.sort_by(f64::total_cmp);
    let n = gaps.len();
    let worst = &gaps[n - (n / 100).max(1)..];
    let round = |v: f64| (v * 10.0).round() / 10.0;
    Some(json!({
        "fps": round(n as f64 * 1000.0 / total),
        "low_1pct": round(1000.0 * worst.len() as f64 / worst.iter().sum::<f64>()),
        "median_ms": round(gaps[n / 2]),
        "worst_ms": round(gaps[n - 1]),
    }))
}

pub fn run_game_fps(seconds: f64) -> Result<Value, String> {
    let (hwnd, _, _, w, h) = WindowFinder::get_game_window(&WINDOW_TITLES, false).ok_or("the game window is not open in this session")?;
    let times = Arc::new(Mutex::new(Vec::<i64>::new()));
    let sink = Arc::clone(&times);
    let handle = HWND(hwnd as _);
    let measure = || -> windows::core::Result<bool> {
        // SAFETY: plain WinRT/D3D11 set-up; every pointer handed over outlives its call and `handle` is only read.
        unsafe {
            let _ = RoInitialize(RO_INIT_MULTITHREADED);
            let mut device = None;
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                None,
            )?;
            let dxgi: IDXGIDevice = device.expect("device of a successful call").cast()?;
            let device: IDirect3DDevice = CreateDirect3D11DeviceFromDXGIDevice(&dxgi)?.cast()?;
            let item: GraphicsCaptureItem = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?.CreateForWindow(handle)?;
            let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(&device, DirectXPixelFormat::B8G8R8A8UIntNormalized, 3, item.Size()?)?;
            let session = pool.CreateCaptureSession(&item)?;
            let _ = session.SetIsBorderRequired(false);
            let _ = session.SetMinUpdateInterval(TimeSpan { Duration: 10_000 });
            pool.FrameArrived(&TypedEventHandler::new(move |p: Ref<Direct3D11CaptureFramePool>, _| {
                if let Some(p) = p.as_ref() {
                    while let Ok(frame) = p.TryGetNextFrame() {
                        if let Ok(t) = frame.SystemRelativeTime() {
                            sink.lock().unwrap_or_else(|e| e.into_inner()).push(t.Duration);
                        }
                        let _ = frame.Close();
                    }
                }
                Ok(())
            }))?;
            session.StartCapture()?;
            std::thread::sleep(Duration::from_secs_f64(seconds));
            let _ = session.Close();
            let _ = pool.Close();
            Ok(GetForegroundWindow() == handle)
        }
    };
    let in_front = measure().map_err(|e| e.to_string())?;
    let mut out = stats(&times.lock().unwrap_or_else(|e| e.into_inner())).ok_or("the game showed almost no new pictures")?;
    out["in_front"] = json!(in_front);
    out["size"] = json!([w, h]);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stutter_lowers_the_1_percent_low_and_hardly_the_average() {
        let mut t = 0i64;
        let times: Vec<i64> = (0..400)
            .map(|i| {
                t += if i == 200 { 1_000_000 } else { 166_667 };
                t
            })
            .collect();
        let s = stats(&times).expect("enough frames");
        assert!((s["fps"].as_f64().unwrap() - 59.2).abs() < 0.5, "{s}");
        assert!(s["low_1pct"].as_f64().unwrap() < 30.0, "{s}");
        assert_eq!(s["worst_ms"], 100.0);
        assert!(stats(&times[..5]).is_none());
    }
}

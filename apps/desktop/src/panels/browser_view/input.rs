use super::*;

pub(crate) fn should_forward_browser_surface_key(key: &str, modifiers: InputModifiers) -> bool {
    if key.is_empty()
        || matches!(
            key,
            "Control"
                | "Shift"
                | "Alt"
                | "Meta"
                | "Super"
                | "AltGraph"
                | "CapsLock"
                | "NumLock"
                | "ScrollLock"
        )
    {
        return false;
    }
    if modifiers.control || modifiers.meta || modifiers.alt {
        return true;
    }
    matches!(
        key,
        "Enter"
            | "Return"
            | "Backspace"
            | "Tab"
            | "Escape"
            | "Delete"
            | "ArrowUp"
            | "ArrowDown"
            | "ArrowLeft"
            | "ArrowRight"
            | "Home"
            | "End"
            | "PageUp"
            | "PageDown"
            | "Insert"
            | "F1"
            | "F2"
            | "F3"
            | "F4"
            | "F5"
            | "F6"
            | "F7"
            | "F8"
            | "F9"
            | "F10"
            | "F11"
            | "F12"
    )
}

fn map_pointer_button(button: PointerButton) -> Option<BrowserMouseButton> {
    match button {
        PointerButton::Primary => Some(BrowserMouseButton::Left),
        PointerButton::Middle => Some(BrowserMouseButton::Middle),
        PointerButton::Secondary => Some(BrowserMouseButton::Right),
        PointerButton::Back | PointerButton::Forward | PointerButton::Other(_) => None,
    }
}

pub(crate) fn map_host_surface_event_to_browser_msg(
    event: &HostSurfaceEvent,
) -> Option<TerminalBrowserMsg> {
    match event {
        HostSurfaceEvent::PointerDown {
            uv: Some([u, v]),
            button,
            click_count,
            ..
        } if u.is_finite() && v.is_finite() => {
            let button = map_pointer_button(*button)?;
            Some(TerminalBrowserMsg::BrowserSurfacePointer {
                u: u.clamp(0.0, 1.0),
                v: v.clamp(0.0, 1.0),
                button,
                kind: BrowserPointerEventKind::Down,
                click_count: (*click_count).max(1),
            })
        }
        HostSurfaceEvent::PointerUp {
            uv: Some([u, v]),
            button,
            ..
        } if u.is_finite() && v.is_finite() => {
            let button = map_pointer_button(*button)?;
            Some(TerminalBrowserMsg::BrowserSurfacePointer {
                u: u.clamp(0.0, 1.0),
                v: v.clamp(0.0, 1.0),
                button,
                kind: BrowserPointerEventKind::Up,
                click_count: 1,
            })
        }
        HostSurfaceEvent::PointerMove {
            uv: Some([u, v]), ..
        } if u.is_finite() && v.is_finite() => Some(TerminalBrowserMsg::BrowserSurfacePointer {
            u: u.clamp(0.0, 1.0),
            v: v.clamp(0.0, 1.0),
            button: BrowserMouseButton::Left,
            kind: BrowserPointerEventKind::Move,
            click_count: 0,
        }),
        HostSurfaceEvent::Wheel {
            uv: Some([u, v]),
            delta_x,
            delta_y,
            ..
        } if u.is_finite()
            && v.is_finite()
            && delta_x.is_finite()
            && delta_y.is_finite()
            && (delta_x.abs() > f32::EPSILON || delta_y.abs() > f32::EPSILON) =>
        {
            // NanaUI wheel deltas follow winit orientation (negative Y scrolls down),
            // while CDP mouseWheel follows DOM WheelEvent orientation (positive Y scrolls down).
            let dx = if *delta_x == 0.0 { 0.0 } else { -*delta_x };
            let dy = if *delta_y == 0.0 { 0.0 } else { -*delta_y };
            Some(TerminalBrowserMsg::BrowserSurfaceWheel {
                u: u.clamp(0.0, 1.0),
                v: v.clamp(0.0, 1.0),
                delta_x: dx,
                delta_y: dy,
            })
        }
        HostSurfaceEvent::KeyDown { key, modifiers, .. }
            if should_forward_browser_surface_key(&key.0, *modifiers) =>
        {
            Some(TerminalBrowserMsg::BrowserSurfaceKey {
                key: key.0.to_string(),
                shift: modifiers.shift,
                ctrl: modifiers.control,
                alt: modifiers.alt,
                meta: modifiers.meta,
            })
        }
        HostSurfaceEvent::TextInput { text } if !text.is_empty() => {
            Some(TerminalBrowserMsg::BrowserSurfaceText(text.clone()))
        }
        HostSurfaceEvent::CompositionUpdate { preedit, .. } => {
            Some(TerminalBrowserMsg::BrowserSurfaceComposition {
                preedit: preedit.clone(),
                is_end: false,
            })
        }
        HostSurfaceEvent::CompositionEnd => Some(TerminalBrowserMsg::BrowserSurfaceComposition {
            preedit: String::new(),
            is_end: true,
        }),
        _ => None,
    }
}

pub(super) fn host_surface_event_bounds(event: &HostSurfaceEvent) -> Option<(f32, f32)> {
    match event {
        HostSurfaceEvent::PointerDown { bounds, .. }
        | HostSurfaceEvent::PointerUp { bounds, .. }
        | HostSurfaceEvent::PointerMove { bounds, .. }
        | HostSurfaceEvent::Wheel { bounds, .. } => {
            (bounds.width > 0.0 && bounds.height > 0.0).then_some((bounds.width, bounds.height))
        }
        _ => None,
    }
}

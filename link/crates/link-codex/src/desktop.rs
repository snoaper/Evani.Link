use anyhow::{Context, Result, bail, ensure};
use link_proto::assist::{Action, MAX_TEXT, Point};
use serde_json::Value;

pub fn stroke(c: char) -> Result<(u16, bool)> {
    let code = match c {
        'a'..='z' => (4 + c as u16 - 'a' as u16, false),
        'A'..='Z' => (4 + c as u16 - 'A' as u16, true),
        ' ' => (44, false),
        _ => {
            let plain = "1234567890-=[]\\;'\x60,./";
            let upper = "!@#$%^&*()_+{}|:\"~<>?";
            let keys = [
                30, 31, 32, 33, 34, 35, 36, 37, 38, 39, 45, 46, 47, 48, 49, 51, 52, 53, 54, 55, 56,
            ];
            if let Some(i) = plain.find(c) {
                (keys[i], false)
            } else if let Some(i) = upper.find(c) {
                (keys[i], true)
            } else {
                bail!(
                    "Use printable US keyboard characters. Line breaks must be separate Enter actions."
                )
            }
        }
    };
    Ok(code)
}

fn key(name: &str) -> Result<u16> {
    let s = name.to_ascii_lowercase();
    Ok(match s.as_str() {
        "ctrl" | "control" => 224,
        "shift" => 225,
        "alt" | "option" => 226,
        "cmd" | "command" => 227,
        "enter" | "return" => 40,
        "escape" | "esc" => 41,
        "backspace" => 42,
        "tab" => 43,
        "space" => 44,
        "home" => 74,
        "pageup" => 75,
        "delete" => 76,
        "end" => 77,
        "pagedown" => 78,
        "right" => 79,
        "left" => 80,
        "down" => 81,
        "up" => 82,
        _ if s.len() == 1 => stroke(s.chars().next().unwrap())?.0,
        _ if s.starts_with('f') => {
            let k = s[1..].parse::<u16>()?;
            ensure!((1..=12).contains(&k), "Use F1 to F12.");
            57 + k
        }
        _ => bail!("Unsupported key name."),
    })
}

pub fn action(a: &Value, width: u16, height: u16) -> Result<Action> {
    let num = |n: &str| {
        a[n].as_u64()
            .and_then(|v| u16::try_from(v).ok())
            .context("Supply a pixel coordinate from the screenshot.")
    };
    let at = |x, y| -> Result<Point> {
        let p = Point {
            x: num(x)?,
            y: num(y)?,
            width,
            height,
        };
        ensure!(
            p.x < width && p.y < height,
            "The position is outside this screenshot."
        );
        Ok(p)
    };
    Ok(match a["action"].as_str().unwrap_or_default() {
        "move" => Action::Move(at("x", "y")?),
        "click" | "right_click" | "double_click" => Action::Click {
            at: at("x", "y")?,
            right: a["action"] == "right_click",
            double: a["action"] == "double_click",
        },
        "drag" => Action::Drag {
            start: at("x", "y")?,
            end: at("end_x", "end_y")?,
        },
        "scroll" => {
            let steps = a["steps"].as_i64().context("Specify wheel steps.")?;
            ensure!(
                steps != 0 && steps.abs_diff(0) <= 20,
                "Use 1 to 20 steps in either direction."
            );
            Action::Scroll {
                at: at("x", "y")?,
                steps: steps as i16,
            }
        }
        "type" => {
            let s = a["text"].as_str().context("Specify text.")?;
            ensure!(
                !s.is_empty() && s.len() <= MAX_TEXT,
                "Use 1 to 256 printable US keyboard characters."
            );
            Action::Text {
                strokes: s.chars().map(stroke).collect::<Result<_>>()?,
            }
        }
        "key" => {
            let chord: Vec<u16> = a["key"]
                .as_str()
                .context("Specify a key or chord.")?
                .split('+')
                .map(|s| key(s.trim()))
                .collect::<Result<_>>()?;
            let (&last, mods) = chord.split_last().context("Missing key")?;
            ensure!(
                last < 224
                    && mods.len() <= 3
                    && mods.iter().all(|n| (224..=227).contains(n))
                    && !(mods.contains(&224) && mods.contains(&226) && last == 76),
                "Unsupported chord."
            );
            Action::Keys { chord }
        }
        _ => bail!("Choose a listed desktop action."),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn check_inputs() {
        assert!(action(&json!({"action":"click","x":640,"y":1}), 640, 360).is_err());
        assert!(action(&json!({"action":"type","text":"line\n"}), 640, 360).is_err());
        assert!(action(&json!({"action":"key","key":"ctrl+alt+delete"}), 640, 360).is_err());
        assert_eq!(
            action(&json!({"action":"key","key":"Ctrl+S"}), 640, 360).unwrap(),
            Action::Keys {
                chord: vec![224, 22]
            }
        );
        assert_eq!(
            action(&json!({"action":"key","key":"Cmd+S"}), 640, 360).unwrap(),
            Action::Keys {
                chord: vec![227, 22]
            }
        );
        assert_eq!(key("Option").unwrap(), key("Alt").unwrap());
        for n in 32u8..=126 {
            assert!(stroke(n as char).is_ok())
        }
    }
}

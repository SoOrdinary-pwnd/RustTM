//! Power plans through powercfg (used by Gaming Mode).

use super::winutil::run_hidden;

pub const ULTIMATE: &str = "e9a42b02-d5df-448d-aa00-03f14749eb61";
pub const HIGH_PERFORMANCE: &str = "8c5e7fda-e8bf-4a96-9a85-a6e23a8c635c";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PowerPlan {
    pub guid: String,
    pub name: String,
    pub active: bool,
}

fn is_guid(t: &str) -> bool {
    t.len() == 36 && t.chars().filter(|c| *c == '-').count() == 4 && t.chars().all(|c| c.is_ascii_hexdigit() || c == '-')
}

/// "Power Scheme GUID: 381b4222-...  (Balanced) *" → plan. Works with localized output too,
/// since only the GUID, the parentheses and the trailing star are used.
fn parse_line(line: &str) -> Option<PowerPlan> {
    let guid = line.split_whitespace().find(|t| is_guid(t))?.to_ascii_lowercase();
    let after = &line[line.to_ascii_lowercase().find(&guid)? + guid.len()..];
    let name = match (after.find('('), after.rfind(')')) {
        (Some(a), Some(b)) if b > a => after[a + 1..b].trim().to_string(),
        _ => guid.clone(),
    };
    Some(PowerPlan { guid, name, active: line.trim_end().ends_with('*') })
}

/// All power plans on this PC.
pub fn list() -> Vec<PowerPlan> {
    run_hidden("powercfg", &["/list"]).map(|out| out.lines().filter_map(parse_line).collect()).unwrap_or_default()
}

pub fn active(plans: &[PowerPlan]) -> Option<&PowerPlan> {
    plans.iter().find(|p| p.active)
}

/// Currently active plan (one powercfg call).
pub fn current() -> Option<PowerPlan> {
    let out = run_hidden("powercfg", &["/getactivescheme"]).ok()?;
    out.lines().find_map(parse_line).map(|mut p| {
        p.active = true;
        p
    })
}

pub fn is_ultimate(p: &PowerPlan) -> bool {
    p.guid == ULTIMATE || p.name.to_lowercase().contains("ultimate")
}

pub fn is_high(p: &PowerPlan) -> bool {
    p.guid == HIGH_PERFORMANCE || p.name.to_lowercase().contains("high performance")
}

/// The plan Gaming Mode should use: the user's choice if it exists, else Ultimate, else High performance.
pub fn gaming_target<'a>(plans: &'a [PowerPlan], preferred_guid: &str) -> Option<&'a PowerPlan> {
    if !preferred_guid.is_empty()
        && let Some(p) = plans.iter().find(|p| p.guid.eq_ignore_ascii_case(preferred_guid))
    {
        return Some(p);
    }
    plans.iter().find(|p| is_ultimate(p)).or_else(|| plans.iter().find(|p| is_high(p)))
}

pub fn set_active(guid: &str) -> Result<(), String> {
    run_hidden("powercfg", &["/setactive", guid]).map(|_| ()).map_err(|e| e.to_string())
}

/// Adds Windows' hidden "Ultimate Performance" plan to the list (it is not activated).
pub fn add_ultimate() -> Result<String, String> {
    let out = run_hidden("powercfg", &["-duplicatescheme", ULTIMATE]).map_err(|e| e.to_string())?;
    out.lines().find_map(parse_line).map(|p| p.name).ok_or_else(|| "powercfg gave no plan back".to_string())
}

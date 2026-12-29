use crate::format::table;

pub fn run() -> anyhow::Result<()> {
    let sources = debrief_capture::sources()?;

    section(
        "Microphones (--mic)",
        &["ID", "Name"],
        sources.microphones.iter().map(|mic| {
            let default = if mic.is_default { " (default)" } else { "" };
            vec![mic.id.clone(), format!("{}{default}", mic.name)]
        }),
    );
    #[cfg(windows)]
    section(
        "Outputs",
        &["Name", "Default", "Default for calls"],
        debrief_capture::outputs()?.iter().map(|output| {
            let yes = |value: bool| if value { "yes" } else { "" }.to_string();
            vec![
                output.name.clone(),
                yes(output.is_default),
                yes(output.is_default_for_calls),
            ]
        }),
    );
    section(
        "Apps for system audio (--app)",
        &["Bundle ID", "Name"],
        sources
            .apps
            .iter()
            .map(|app| vec![app.bundle_id.clone(), app.name.clone()]),
    );
    section(
        "Screens (--screen)",
        &["ID", "Size in points"],
        sources.displays.iter().map(|display| {
            vec![
                display.id.to_string(),
                format!("{} × {}", display.width, display.height),
            ]
        }),
    );
    section(
        "Windows (--window)",
        &["ID", "App", "Title", "Size in points"],
        sources.windows.iter().map(|window| {
            vec![
                window.id.to_string(),
                window.app.clone(),
                window.title.clone(),
                format!("{} × {}", window.width, window.height),
            ]
        }),
    );
    Ok(())
}

/// Prints nothing when there are no rows.
fn section(title: &str, header: &[&str], rows: impl Iterator<Item = Vec<String>>) {
    let mut all = vec![header.iter().map(|cell| cell.to_string()).collect()];
    all.extend(rows);
    if all.len() > 1 {
        println!("{title}\n{}\n", table(&all));
    }
}

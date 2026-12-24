//! The results as text.

use super::{
    SearchRequest, SearchResponse, one_detail_index, recommended_index, selection_for_request,
};
use crate::{
    catalog::CatalogCandidate,
    display::{Style, colorize, terminal_safe},
    error::Result,
    selector::{self, SelectionCandidate, SelectionRenderOptions},
};

pub(super) fn render_text_response(
    request: &SearchRequest,
    response: &SearchResponse,
) -> Result<String> {
    if response.results.is_empty() {
        let mut output = vec![format!(
            "{} No matches for {}.",
            colorize(Style::Accent, "::"),
            colorize(
                Style::Package,
                format!("`{}`", terminal_safe(&response.query))
            )
        )];
        output.extend(response.notes.iter().map(|note| {
            format!(
                "{} {}",
                colorize(Style::Unknown, "note"),
                terminal_safe(note)
            )
        }));
        return Ok(output.join("\n"));
    }

    let recommendation = request
        .recommend
        .then(|| recommended_index(&response.results, &response.query));
    let display_candidates: Vec<_> = response.results.iter().map(selection_candidate).collect();
    let rendered = selector::render_candidates(
        &display_candidates,
        SelectionRenderOptions {
            recommended_index: recommendation,
        },
    )
    .expect("a non-empty search candidate list is always renderable");

    let result_word = if response.results.len() == 1 {
        "result"
    } else {
        "results"
    };
    let mut output = vec![
        format!(
            "{} {} {} for {} {}",
            colorize(Style::Accent, "::"),
            colorize(Style::Heading, response.results.len().to_string()),
            result_word,
            colorize(
                Style::Package,
                format!("`{}`", terminal_safe(&response.query))
            ),
            colorize(
                Style::Muted,
                format!("on {}", terminal_safe(&response.host.label()))
            )
        ),
        colorize(Style::Muted, "   package  version  [source]  compatibility"),
        String::new(),
        rendered,
    ];
    output.extend(response.notes.iter().map(|note| {
        format!(
            "{} {}",
            colorize(Style::Unknown, "note"),
            terminal_safe(note)
        )
    }));

    if let Some(details) = &request.details {
        let index = one_detail_index(details, response.results.len())?;
        output.push(String::new());
        output.push(response.results[index].render_detail(index + 1, &response.host));
        return Ok(output.join("\n"));
    }

    let selection = selection_for_request(request, response.results.len())?;
    if selection.is_empty() {
        output.push(String::new());
        output.push(format!(
            "{} `--details 1` shows the full card. `--select 1` prints a command. `--interactive` opens the picker.",
            colorize(Style::Hint, "hint")
        ));
    } else {
        output.push(String::new());
        output.push(format!(
            "{} selected actions",
            colorize(Style::Accent, "::")
        ));
        for index in selection {
            let action = &response.results[index].action;
            output.push(format!(
                "  {}  {}",
                colorize(Style::Label, terminal_safe(&action.verb)),
                terminal_safe(&action.command)
            ));
        }
    }

    Ok(output.join("\n"))
}

fn selection_candidate(candidate: &CatalogCandidate) -> SelectionCandidate {
    let mut display = SelectionCandidate::new(&candidate.name)
        .with_source(&candidate.source)
        .with_origin(&candidate.origin)
        .with_compatibility(candidate.compatibility.status);
    if let Some(version) = &candidate.version {
        display = display.with_version(version);
    }
    if let Some(description) = &candidate.description {
        display = display.with_description(description);
    }
    display
}

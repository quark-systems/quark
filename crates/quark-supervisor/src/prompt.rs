//! Prompts on a worker's screen that wait for a keypress: a permission or
//! approval request (run this command? edit this file?) or a question the
//! agent draws as a menu.
//!
//! Agents draw these the same way: a few lines saying what is asked, then a
//! numbered list of choices with a cursor on one of them (Claude Code
//! `❯ 1. Yes`, Codex `› 1. Yes, proceed`, Bob and Gemini `● 1. Allow once`).
//! Kiro CLI draws its choices unnumbered (`> Allow once`, `  Deny once`)
//! above a key hint (`esc to close · ↑↓ to navigate · ↵ to select`), and IBM
//! Bob 2.1 does too (`→ Approve Once`, `  Reject`, then `Press Enter to
//! confirm`); such a menu counts only with that hint under it, so a quoted
//! `>` line in output is never taken for one, and its choices are the rows
//! whose labels line up with the cursor's.
//! Nothing about them reaches a status file or a hook, so the supervisor
//! reads them off the rendered screen and asks them as the worker's
//! question, and an answer picks the choice with the arrow keys and Enter.

/// Cursor marks agents put in front of the selected choice.
const CURSORS: &[&str] = &["❯", "›", ">", "●", "▶", "➤", "→", "◉"];
/// Marks agents put in front of the other choices.
const UNSELECTED: &[&str] = &["○", "◯"];
/// Box-drawing characters agents frame a prompt with.
const FRAME: &[char] = &[
    '│', '┃', '║', '|', '╭', '╮', '╰', '╯', '─', '━', '═', '┌', '┐', '└', '┘', '├', '┤', '╔', '╗',
    '╚', '╝',
];
/// The menu must end within this many non-blank lines of the screen's
/// bottom: a prompt is what the agent drew last, so a numbered list higher
/// up is output the agent has moved past.
const NEAR_BOTTOM: usize = 12;
/// Most lines above the choices quoted as what the prompt asks.
const CONTEXT_LINES: usize = 8;

/// A prompt on screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Prompt {
    /// Stable for the same prompt, so it is asked once: `screen-` and a
    /// hash of what it asks and its choices.
    pub key: String,
    /// The lines above the choices: what is asked.
    pub context: Vec<String>,
    /// The choices' labels, in order; choice `n` is `options[n - 1]`.
    pub options: Vec<String>,
    /// Index into `options` of the choice the cursor is on.
    pub selected: usize,
    /// The key that picks each choice, for a prompt answered by a key
    /// rather than a cursor (IBM Bob's license, `Press y to accept or n to
    /// decline`); empty for a menu.
    pub keys: Vec<String>,
}

impl Prompt {
    /// The question the worker is recorded asking. The app reads its
    /// context and choices back (app/src/screenPrompt.ts): keep the shape.
    pub fn question(&self) -> String {
        let mut q = String::from(
            "My terminal shows a prompt waiting for a keypress (a permission or approval \
             request, or a menu), so I cannot go on until it is answered.",
        );
        if !self.context.is_empty() {
            q.push_str("\n\n```\n");
            q.push_str(&self.context.join("\n"));
            q.push_str("\n```");
        }
        q.push_str("\n\nChoices:");
        for (i, o) in self.options.iter().enumerate() {
            q.push_str(&format!("\n{}. {o}", i + 1));
        }
        q.push_str(
            "\n\nAnswer with the number of the choice (or its label); Quark selects it on \
             my screen.",
        );
        q
    }

    /// The index of the choice `answer` names: its number (`2`, `2.`,
    /// `2. Yes`), or a label it matches. `Err` says why not.
    pub fn choice(&self, answer: &str) -> Result<usize, String> {
        choose_in(&self.options, answer)
    }
}

/// The index of the choice `answer` names among `options`: its number
/// (`2`, `2.`, `2. Yes`), or a label it matches. `Err` says why not.
pub fn choose_in(options: &[String], answer: &str) -> Result<usize, String> {
    let a = answer.trim();
    let refusal = || {
        let list: Vec<String> = options
            .iter()
            .enumerate()
            .map(|(i, o)| format!("{}. {o}", i + 1))
            .collect();
        format!(
            "\"{a}\" names none of the prompt's choices; answer with one number: {}",
            list.join("; ")
        )
    };
    let digits: String = a.chars().take_while(char::is_ascii_digit).collect();
    let rest = a[digits.len()..].trim_start();
    if !digits.is_empty() && (rest.is_empty() || rest.starts_with(['.', ')', ' ', ':'])) {
        let n: usize = digits.parse().map_err(|_| refusal())?;
        return (1..=options.len())
            .contains(&n)
            .then(|| n - 1)
            .ok_or_else(refusal);
    }
    let lower = a.to_lowercase();
    if let Some(i) = options.iter().position(|o| o.to_lowercase() == lower) {
        return Ok(i);
    }
    let starts: Vec<usize> = (0..options.len())
        .filter(|&i| options[i].to_lowercase().starts_with(&lower))
        .collect();
    match starts.as_slice() {
        [i] => Ok(*i),
        _ => Err(refusal()),
    }
}

/// Key prefix of a decision raised for a harness permission request,
/// after the harness's request id (`opencode-perm-per_…`).
pub const PERMISSION_KEY_PREFIX: &str = "opencode-perm-";

/// Whether a decision key is a harness permission request's.
pub fn is_permission_key(key: &str) -> bool {
    key.starts_with(PERMISSION_KEY_PREFIX)
}

/// Whether a hold id (`<task>:<key>`, as a worker question's engine id)
/// names a harness permission request. Only the key counts: the last
/// segment when there is a `:`, the whole id when there is none. A task
/// id may itself start with the permission prefix (`opencode-perm-fix`)
/// and still ask ordinary questions.
pub fn is_permission_hold_id(hold_id: &str) -> bool {
    match hold_id.rsplit_once(':') {
        Some((_, key)) => is_permission_key(key),
        None => is_permission_key(hold_id),
    }
}

/// The decision key for a harness permission request.
pub fn permission_key(request_id: &str) -> String {
    format!("{PERMISSION_KEY_PREFIX}{request_id}")
}

/// Key prefix of a decision raised for a harness form (OpenCode's
/// `form.created`), after the form's id (`form:<id>`).
pub const FORM_KEY_PREFIX: &str = "form:";

/// Whether a decision key is a harness form's.
pub fn is_form_key(key: &str) -> bool {
    key.starts_with(FORM_KEY_PREFIX)
}

/// The decision key for a harness form.
pub fn form_key(form_id: &str) -> String {
    format!("{FORM_KEY_PREFIX}{form_id}")
}

/// The question a harness form is recorded as. Field titles, descriptions
/// and option labels are the harness's words: shown truncated, never acted
/// on. The answer names a choice per field (see [`build_form_answer`]).
pub fn form_question(
    title: &str,
    fields: &[quark_core::worker::FormField],
    nested: bool,
) -> String {
    form_question_with_dropped(title, fields, nested, &[])
}

pub fn form_question_with_dropped(
    title: &str,
    fields: &[quark_core::worker::FormField],
    nested: bool,
    dropped: &[String],
) -> String {
    let mut q = String::from(
        "My terminal shows a question waiting for an answer, so I cannot go on until it is answered.",
    );
    if nested {
        q.push_str(" It comes from a subagent.");
    }
    if !title.trim().is_empty() {
        q.push_str("\n\n");
        q.push_str(&truncate(title.trim(), 300));
    }
    for f in fields {
        q.push_str("\n\n");
        q.push_str(&format!("{} ({})", truncate(&f.title, 200), f.key));
        if !f.description.trim().is_empty() {
            q.push('\n');
            q.push_str(&truncate(&f.description, 300));
        }
        if f.field_type == "external" {
            q.push_str(
                "\nThis field is a link: a person has to open it; it cannot be answered here.",
            );
            if let Some(url) = &f.url {
                q.push_str(&format!("\n{}", truncate(url, 500)));
            }
        } else if !f.options.is_empty() {
            q.push_str("\nChoices:");
            for o in &f.options {
                q.push_str("\n- ");
                q.push_str(&truncate(o.display(), 200));
                if !o.description.trim().is_empty() {
                    q.push_str(" — ");
                    q.push_str(&truncate(&o.description, 200));
                }
            }
            if f.custom {
                q.push_str("\n- (free text)");
            }
        } else if matches!(f.field_type.as_str(), "number" | "integer") {
            q.push_str(&format!(
                "\n{}",
                match (f.min.clone(), f.max.clone()) {
                    (Some(lo), Some(hi)) => format!("A number from {lo} to {hi}."),
                    (Some(lo), None) => format!("A number of at least {lo}."),
                    (None, Some(hi)) => format!("A number of at most {hi}."),
                    (None, None) => "A number.".into(),
                }
            ));
        } else if f.field_type == "boolean" {
            q.push_str("\nYes or no (true or false).");
        } else if f.field_type == "multiselect" {
            match (f.min_items, f.max_items) {
                (Some(lo), Some(hi)) => q.push_str(&format!("\nChoose from {lo} to {hi} items.")),
                (Some(lo), None) => q.push_str(&format!("\nChoose at least {lo} items.")),
                (None, Some(hi)) => q.push_str(&format!("\nChoose at most {hi} items.")),
                (None, None) => {}
            }
        } else if f.field_type == "string" {
            match (f.min_length, f.max_length) {
                (Some(lo), Some(hi)) => {
                    q.push_str(&format!("\nText from {lo} to {hi} characters."));
                }
                (Some(lo), None) => q.push_str(&format!("\nText of at least {lo} characters.")),
                (None, Some(hi)) => q.push_str(&format!("\nText of at most {hi} characters.")),
                (None, None) => {}
            }
            if let Some(pattern) = &f.pattern {
                q.push_str(&format!("\nMust match: {}", truncate(pattern, 200)));
            }
            if f.custom {
                q.push_str("\nFree text.");
            }
        } else if f.custom {
            q.push_str("\nFree text.");
        }
    }
    if !dropped.is_empty() {
        q.push_str(&format!(
            "\n\nSome fields could not be read and were left out: {}. Answer only the fields shown above.",
            dropped
                .iter()
                .map(|d| truncate(d, 100))
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    if !fields.is_empty() {
        let keys = fields
            .iter()
            .map(|f| format!("\"{}\": <choice>", f.key))
            .collect::<Vec<_>>()
            .join(", ");
        q.push_str(&format!(
            "\n\nAnswer as a JSON object naming each key, for example {{{keys}}}. \
             A form with one field also takes its choice alone."
        ));
    }
    q
}

/// Validate a coordinator's answer to a form against its recorded fields
/// and build the answer object the harness expects: field key to option
/// value (a list for `multiselect`). A single-field form also takes the
/// option's label or value alone. Anything that does not fit is refused
/// with what is allowed; nothing is guessed and nothing defaults to the
/// first choice.
pub fn build_form_answer(
    fields: &[quark_core::worker::FormField],
    answer: &str,
) -> Result<serde_json::Value, String> {
    let parsed: Option<serde_json::Value> = serde_json::from_str(answer.trim()).ok();
    if let Some(serde_json::Value::Object(map)) = parsed.clone() {
        return build_from_object(fields, &map);
    }
    if fields.len() == 1 {
        let f = &fields[0];
        if let Some(v) = parsed {
            if let Some(one) = single_value(f, &v) {
                let mut out = serde_json::Map::new();
                out.insert(f.key.clone(), one);
                return Ok(serde_json::Value::Object(out));
            }
        }
        if let Some(one) = single_value(f, &serde_json::Value::String(answer.trim().to_string())) {
            let mut out = serde_json::Map::new();
            out.insert(f.key.clone(), one);
            return Ok(serde_json::Value::Object(out));
        }
    }
    Err(format!(
        "answer must name a choice for each field{}: {}",
        if fields.len() == 1 { "" } else { "s" },
        fields
            .iter()
            .map(|f| format!("{} ({} allowed)", f.key, allowed(f)))
            .collect::<Vec<_>>()
            .join(", ")
    ))
}

fn allowed(f: &quark_core::worker::FormField) -> String {
    if f.field_type == "external" {
        return "a person opening the link".into();
    }
    if matches!(f.field_type.as_str(), "number" | "integer") {
        return match (f.min.as_ref(), f.max.as_ref()) {
            (Some(lo), Some(hi)) => format!("a number from {lo} to {hi}"),
            (Some(lo), None) => format!("a number of at least {lo}"),
            (None, Some(hi)) => format!("a number of at most {hi}"),
            (None, None) => "a number".into(),
        };
    }
    if f.field_type == "boolean" {
        return "true or false".into();
    }
    if f.field_type == "multiselect" {
        let items = match (f.min_items, f.max_items) {
            (Some(lo), Some(hi)) => format!(" from {lo} to {hi} items"),
            (Some(lo), None) => format!(" of at least {lo} items"),
            (None, Some(hi)) => format!(" of at most {hi} items"),
            (None, None) => String::new(),
        };
        return if f.options.is_empty() {
            format!("a list of choices{items}")
        } else {
            format!(
                "a list{items} of {}",
                f.options
                    .iter()
                    .map(|o| o.display().to_string())
                    .collect::<Vec<_>>()
                    .join(" or ")
            )
        };
    }
    if f.options.is_empty() {
        let mut text = "free text".to_string();
        if let Some(lo) = f.min_length {
            text.push_str(&format!(" of at least {lo} characters"));
        }
        if let Some(hi) = f.max_length {
            text.push_str(&format!(" of at most {hi} characters"));
        }
        if let Some(pattern) = &f.pattern {
            text.push_str(&format!(" matching {pattern}"));
        }
        return text;
    }
    f.options
        .iter()
        .map(|o| o.display().to_string())
        .collect::<Vec<_>>()
        .join(" or ")
        + if f.custom { " or free text" } else { "" }
}

fn build_from_object(
    fields: &[quark_core::worker::FormField],
    map: &serde_json::Map<String, serde_json::Value>,
) -> Result<serde_json::Value, String> {
    let mut out = serde_json::Map::new();
    for (k, _) in map {
        if !fields.iter().any(|f| &f.key == k) {
            return Err(format!("no field {k:?} in this form"));
        }
    }
    for f in fields {
        match map.get(&f.key) {
            Some(v) => {
                out.insert(
                    f.key.clone(),
                    single_value(f, v)
                        .ok_or_else(|| format!("{}: allowed: {}", f.key, allowed(f)))?,
                );
            }
            None if f.required => {
                return Err(format!("{} is required: allowed: {}", f.key, allowed(f)));
            }
            None => {}
        }
    }
    Ok(serde_json::Value::Object(out))
}

fn single_value(
    f: &quark_core::worker::FormField,
    v: &serde_json::Value,
) -> Option<serde_json::Value> {
    // A link a person opens: never answered from here.
    if f.field_type == "external" {
        return None;
    }
    if f.field_type == "number" || f.field_type == "integer" {
        let n = v
            .as_f64()
            .or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))?;
        if !n.is_finite() {
            return None;
        }
        if f.field_type == "integer" && n.fract() != 0.0 {
            return None;
        }
        if f.min
            .as_ref()
            .and_then(|lo| lo.as_f64())
            .is_some_and(|lo| n < lo)
            || f.max
                .as_ref()
                .and_then(|hi| hi.as_f64())
                .is_some_and(|hi| n > hi)
        {
            return None;
        }
        return Some(if f.field_type == "integer" {
            serde_json::json!(n as i64)
        } else {
            serde_json::json!(n)
        });
    }
    if f.field_type == "boolean" {
        return match v {
            serde_json::Value::Bool(b) => Some(serde_json::Value::Bool(*b)),
            serde_json::Value::String(s) if s.trim().eq_ignore_ascii_case("true") => {
                Some(serde_json::Value::Bool(true))
            }
            serde_json::Value::String(s) if s.trim().eq_ignore_ascii_case("false") => {
                Some(serde_json::Value::Bool(false))
            }
            _ => None,
        };
    }
    if f.field_type == "multiselect" {
        let arr = v.as_array().cloned().or_else(|| {
            v.as_str().map(|s| {
                s.split(',')
                    .map(|p| serde_json::Value::String(p.trim().to_string()))
                    .collect()
            })
        })?;
        if arr.is_empty() && f.required {
            return None;
        }
        if f.min_items.is_some_and(|lo| arr.len() < lo)
            || f.max_items.is_some_and(|hi| arr.len() > hi)
        {
            return None;
        }
        let mut picks = Vec::new();
        for item in arr {
            picks.push(match item {
                serde_json::Value::String(s) if s.trim().is_empty() => return None,
                serde_json::Value::String(s) => match option_value(f, &s) {
                    Some(val) => serde_json::Value::String(val),
                    None if f.custom => serde_json::Value::String(s),
                    None => return None,
                },
                _ => return None,
            });
        }
        return Some(serde_json::Value::Array(picks));
    }
    match v {
        serde_json::Value::String(s) => {
            if s.trim().is_empty() {
                return None;
            }
            if f.field_type == "string" && f.options.is_empty() {
                // Free text: length and pattern bound it.
                let len = s.chars().count();
                if f.min_length.is_some_and(|lo| len < lo)
                    || f.max_length.is_some_and(|hi| len > hi)
                {
                    return None;
                }
                if let Some(pattern) = &f.pattern {
                    // `pattern` is a JavaScript expression; one Rust's
                    // regex cannot compile (a lookahead) is left to
                    // OpenCode instead of refusing every answer.
                    if let Ok(re) = regex::Regex::new(pattern) {
                        if !re.is_match(s) {
                            return None;
                        }
                    }
                }
            }
            if let Some(val) = option_value(f, s) {
                Some(serde_json::Value::String(val))
            } else if f.custom || f.options.is_empty() {
                Some(serde_json::Value::String(s.clone()))
            } else {
                None
            }
        }
        _ => None,
    }
}

/// The option value for an answer naming it by value or label. Two
/// options sharing a label cannot be told apart by it: refuse, so the
/// caller asks for the value instead.
fn option_value(f: &quark_core::worker::FormField, s: &str) -> Option<String> {
    let by_value: Vec<_> = f.options.iter().filter(|o| o.value == s).collect();
    if !by_value.is_empty() {
        return by_value.first().map(|o| o.value.clone());
    }
    let by_label: Vec<_> = f
        .options
        .iter()
        .filter(|o| o.display() == s || (!o.label.is_empty() && o.label == s))
        .collect();
    if by_label.len() == 1 {
        by_label.first().map(|o| o.value.clone())
    } else {
        None
    }
}

/// A harness permission request, as the worker is asked it. The harness's
/// words (`action`, `resources`) are untrusted: shown truncated, never
/// acted on. `has_save` is whether the harness would let `always` approve
/// anything (OpenCode offers it only when its `save` patterns are
/// non-empty); the `always` choice says what that approval changes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PermissionPrompt {
    pub key: String,
    pub options: Vec<String>,
    /// The harness decision each option sends: `once`, `always` or
    /// `reject`, in the same order as `options`.
    pub decisions: Vec<&'static str>,
}

/// The prompt for a permission request `request_id`, with an `always`
/// choice when `has_save`.
pub fn permission(request_id: &str, has_save: bool) -> PermissionPrompt {
    let mut options = vec!["Allow once".to_string()];
    let mut decisions = vec!["once"];
    if has_save {
        options.push(
            "Allow always — saves an approval for this project, so OpenCode \
             does not ask again for these"
                .to_string(),
        );
        decisions.push("always");
    }
    options.push("Reject".to_string());
    decisions.push("reject");
    PermissionPrompt {
        key: permission_key(request_id),
        options,
        decisions,
    }
}

impl PermissionPrompt {
    /// The question the worker is recorded asking, in the shape the app
    /// shows as buttons (app/src/screenPrompt.ts): the same lead and
    /// `Choices:` list as a screen prompt, but the answer is sent to the
    /// harness, not pressed on the worker's screen.
    pub fn question(&self, action: &str, resources: &[String]) -> String {
        let mut q = String::from(
            "My terminal shows a prompt waiting for a keypress (a permission or approval \
             request, or a menu), so I cannot go on until it is answered.",
        );
        q.push_str("\n\n```\n");
        q.push_str(&format!("OpenCode asks before: {action}"));
        for r in resources.iter().take(5) {
            q.push('\n');
            q.push_str(&truncate(r, 200));
        }
        if resources.len() > 5 {
            q.push_str(&format!("\n… and {} more", resources.len() - 5));
        }
        q.push_str("\n```");
        q.push_str("\n\nChoices:");
        for (i, o) in self.options.iter().enumerate() {
            q.push_str(&format!("\n{}. {o}", i + 1));
        }
        q.push_str(
            "\n\nAnswer with the number of the choice (or its label); Quark sends it \
             to OpenCode.",
        );
        q
    }

    /// The harness decision `answer` names. Only the choice itself
    /// counts: its number (`1`, `1.`, `1. Allow once`), its exact full
    /// label, its short name (`Allow once`, `Allow always`, `Reject`)
    /// or the decision's own name (`once`, `always`, `reject`) — case
    /// and surrounding spaces, quotes and one final full stop aside.
    /// A prefix (`allow`) or a sentence naming a choice, however
    /// plainly, is refused: a refusal must never become a permission.
    /// `Err` lists the choices.
    pub fn decision(&self, answer: &str) -> Result<&'static str, String> {
        let a = strip_wrapper(answer.trim());
        // The decision's own name.
        if let Some(d) = self.decisions.iter().find(|d| a.eq_ignore_ascii_case(d)) {
            return Ok(d);
        }
        // The choice's number, optionally with its label after it.
        let digits: String = a.chars().take_while(char::is_ascii_digit).collect();
        if !digits.is_empty() {
            let rest = a[digits.len()..].trim_start();
            if rest.is_empty() || rest.starts_with(['.', ')']) {
                let n: usize = digits.parse().map_err(|_| self.refusal(answer))?;
                if (1..=self.options.len()).contains(&n) {
                    let label = strip_wrapper(rest.trim_start_matches(['.', ')']).trim());
                    if label.is_empty()
                        || label.eq_ignore_ascii_case(&self.options[n - 1])
                        || self.names(n - 1, &label)
                    {
                        return Ok(self.decisions[n - 1]);
                    }
                }
            }
        }
        // The exact full label or short name.
        for (i, o) in self.options.iter().enumerate() {
            if a.eq_ignore_ascii_case(o) || self.names(i, &a) {
                return Ok(self.decisions[i]);
            }
        }
        Err(self.refusal(answer))
    }

    /// Whether `label` is the short name of choice `i`.
    fn names(&self, i: usize, label: &str) -> bool {
        label.eq_ignore_ascii_case(match self.decisions[i] {
            "once" => "Allow once",
            "always" => "Allow always",
            _ => "Reject",
        })
    }

    fn refusal(&self, answer: &str) -> String {
        format!(
            "\"{answer}\" names none of the prompt's choices; answer with one number: {}",
            self.options
                .iter()
                .enumerate()
                .map(|(i, o)| format!("{}. {o}", i + 1))
                .collect::<Vec<_>>()
                .join("; ")
        )
    }
}

/// The decision a label stands for, when the label starts with a choice's
/// short name (`Allow once`, `Allow always`, `Reject`) and what follows is
/// only an annotation: nothing, or a separator (`(`, `—`, `-`, `:`, `;`,
/// `,`, terminal punctuation) and the annotation after it. A longer word
/// (`Rejecting`), a sentence (`Allow once is not safe: reject`) or any
/// other word after the name counts for nothing, so a negated or longer
/// label can never map to a choice. Case-insensitive.
pub fn decision_for_label(label: &str) -> Option<&'static str> {
    let (decision, short) = [
        ("once", "Allow once"),
        ("always", "Allow always"),
        ("reject", "Reject"),
    ]
    .into_iter()
    .find(|(_, name)| {
        label
            .get(..name.len())
            .is_some_and(|head| head.eq_ignore_ascii_case(name))
    })?;
    let rest = label[short.len()..].trim_start();
    if rest.is_empty() {
        return Some(decision);
    }
    let sep = rest.chars().next()?;
    if !matches!(
        sep,
        '(' | '[' | '—' | '–' | '-' | ':' | ';' | ',' | '.' | '!' | '?'
    ) {
        return None;
    }
    if matches!(sep, '.' | '!' | '?') {
        return rest[sep.len_utf8()..].trim().is_empty().then_some(decision);
    }
    // An annotation must say something after its separator.
    (!rest[sep.len_utf8()..].trim().is_empty()).then_some(decision)
}

/// The decision each shown label maps to, against the decisions the
/// original question offered (`original`, e.g. `["once", "always",
/// "reject"]` or `["once", "reject"]`). Every label must map to exactly
/// one original choice, no two to the same one, and `Reject` must be
/// there; `Allow always` only when the original offered it. Dropping
/// `once` or `always` is allowed. `Err` lists the original choices.
pub fn map_permission_options(
    labels: &[String],
    original: &[&'static str],
) -> Result<Vec<&'static str>, String> {
    let original_list: Vec<String> = original
        .iter()
        .map(|d| match *d {
            "once" => "Allow once",
            "always" => "Allow always",
            _ => "Reject",
        })
        .map(str::to_string)
        .collect();
    let refusal = |why: &str| {
        format!(
            "{why}; the original choices are: {}",
            original_list.join("; ")
        )
    };
    if labels.is_empty() {
        return Err(refusal("a permission question shows no options"));
    }
    let mut mapped = Vec::with_capacity(labels.len());
    for label in labels {
        let Some(d) = decision_for_label(label) else {
            return Err(refusal(&format!(
                "option {label:?} does not start with a choice's name (Allow once, \
                 Allow always, Reject) followed only by an annotation"
            )));
        };
        if !original.contains(&d) {
            return Err(refusal(&format!(
                "option {label:?} offers {d}, which the original question did not"
            )));
        }
        if mapped.contains(&d) {
            return Err(refusal(&format!(
                "two options map to {d}: {label:?} repeats an earlier choice"
            )));
        }
        mapped.push(d);
    }
    if !mapped.contains(&"reject") {
        return Err(refusal("the options have no Reject"));
    }
    Ok(mapped)
}

/// The choices a permission question's `Choices:` list offered, in
/// order, when `question` is one the supervisor raised for OpenCode:
/// each as its decision (`once`, `always` or `reject`) and its full
/// label as shown. `None` when it is not one (or its choices do not
/// map cleanly).
fn permission_choices(question: &str) -> Option<(Vec<&'static str>, Vec<String>)> {
    if !question.contains("OpenCode asks before:") {
        return None;
    }
    let at = question.find("\n\nChoices:")? + "\n\nChoices:".len();
    let mut decisions = Vec::new();
    let mut labels = Vec::new();
    for line in question[at..].lines() {
        let line = line.trim();
        if line.is_empty() {
            if !decisions.is_empty() {
                break;
            }
            continue;
        }
        let (num, label) = line.split_once(". ")?;
        if num.parse::<usize>().ok()? != decisions.len() + 1 {
            return None;
        }
        decisions.push(decision_for_label(label.trim())?);
        labels.push(label.trim().to_string());
    }
    if decisions.len() < 2 || !decisions.contains(&"reject") {
        return None;
    }
    Some((decisions, labels))
}

/// The decisions a permission question's `Choices:` list offered, in
/// order, when `question` is one the supervisor raised for OpenCode.
/// `None` when it is not (or its choices do not map cleanly).
pub fn permission_original_decisions(question: &str) -> Option<Vec<&'static str>> {
    permission_choices(question).map(|(decisions, _)| decisions)
}

/// The full labels a permission question's `Choices:` list showed, in
/// order, as [`PermissionPrompt::decision`] accepts them.
/// `None` when `question` is not a permission question.
pub fn permission_original_options(question: &str) -> Option<Vec<String>> {
    permission_choices(question).map(|(_, labels)| labels)
}

/// `text` without surrounding quotes or one final full stop, for an
/// answer written as `"Allow once."` or `'2.'`.
fn strip_wrapper(text: &str) -> String {
    let mut t = text.trim();
    loop {
        let (next, changed) = match (t.strip_prefix(['"', '\'']), t.strip_suffix(['"', '\''])) {
            (Some(a), _) => (a.trim(), true),
            (_, Some(b)) => (b.trim(), true),
            _ => (t, false),
        };
        t = next;
        if !changed {
            break;
        }
    }
    if let Some(body) = t.strip_suffix('.') {
        body.trim_end().to_string()
    } else {
        t.to_string()
    }
}

/// `text` cut to `max` characters, with `…` when cut.
fn truncate(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        Some((at, _)) => format!("{}…", &text[..at]),
        None => text.to_string(),
    }
}

/// One numbered choice row: whether the cursor is on it, its number and
/// its label.
fn option_row(line: &str) -> Option<(bool, usize, String)> {
    let line = unframe(line);
    let (cursor, rest) = match CURSORS.iter().find_map(|c| line.strip_prefix(c)) {
        Some(rest) => (true, rest.trim_start()),
        None => match UNSELECTED.iter().find_map(|c| line.strip_prefix(c)) {
            Some(rest) => (false, rest.trim_start()),
            None => (false, line),
        },
    };
    let digits = rest.chars().take_while(char::is_ascii_digit).count();
    if digits == 0 || digits > 2 {
        return None;
    }
    let after = rest[digits..].strip_prefix('.')?;
    if !after.starts_with(' ') {
        return None;
    }
    let label = after.trim();
    if label.is_empty() {
        return None;
    }
    Some((cursor, rest[..digits].parse().ok()?, label.to_string()))
}

/// A line without the frame around it and the padding inside.
fn unframe(line: &str) -> &str {
    line.trim()
        .trim_matches(|c: char| FRAME.contains(&c))
        .trim()
}

/// Whether a line is only frame or blank.
fn blank(line: &str) -> bool {
    unframe(line).is_empty()
}

/// The prompt `screen` shows, if any. `screen` is the rendered visible
/// screen, one line per row.
pub fn detect(screen: &str) -> Option<Prompt> {
    let lines: Vec<&str> = screen.lines().collect();
    let filled: Vec<usize> = (0..lines.len()).filter(|&i| !blank(lines[i])).collect();
    let bottom = filled.len().saturating_sub(NEAR_BOTTOM);
    let near: &[usize] = &filled[bottom..];

    // The lowest run of rows numbered 1, 2, ... n with the cursor on one.
    // A choice's label can wrap onto a following line, which belongs to it.
    let mut best = None;
    let mut i = 0;
    while i < near.len() {
        let Some((cursor, 1, label)) = option_row(lines[near[i]]) else {
            i += 1;
            continue;
        };
        let first = near[i];
        let mut options = vec![label];
        let mut selected = cursor.then_some(0);
        let mut cursors = usize::from(cursor);
        let mut j = i + 1;
        let mut gap = 0;
        while j < near.len() && gap <= 2 {
            match option_row(lines[near[j]]) {
                Some((c, n, l)) if n == options.len() + 1 => {
                    if c {
                        selected = Some(options.len());
                        cursors += 1;
                    }
                    options.push(l);
                    gap = 0;
                }
                Some(_) => break,
                None => gap += 1,
            }
            j += 1;
        }
        if options.len() >= 2 && cursors == 1 {
            best = Some((first, options, selected.unwrap_or(0)));
        }
        i = j.max(i + 1);
    }
    let mut keys = Vec::new();
    let (first, options, selected) = match best.or_else(|| unnumbered(&lines, near)) {
        Some(b) => b,
        None => {
            let (first, options, k) = key_choices(&lines, near)?;
            keys = k;
            (first, options, 0)
        }
    };

    let context: Vec<String> = {
        let above: Vec<&str> = lines[..first]
            .iter()
            .rev()
            .filter(|l| !blank(l))
            .take(CONTEXT_LINES)
            .map(|l| unframe(l))
            .collect();
        above.into_iter().rev().map(str::to_string).collect()
    };
    let mut seed = context.join("\n");
    for o in &options {
        seed.push('\n');
        seed.push_str(o);
    }
    Some(Prompt {
        key: format!("{KEY_PREFIX}{:08x}", fnv(seed.as_bytes()) as u32),
        context,
        options,
        selected,
        keys,
    })
}

/// A prompt answered by a single key, from its hint near the bottom:
/// `Press y to accept or n to decline` (IBM Bob's license agreement on its
/// first run). Returns the hint's line, the choices (`Accept`, `Decline`)
/// and the key for each. Only one letter or digit counts as a key, so text
/// such as "press Enter to open" is never read as a choice.
fn key_choices(lines: &[&str], near: &[usize]) -> Option<(usize, Vec<String>, Vec<String>)> {
    near.iter().rev().find_map(|&i| {
        let line = unframe(lines[i]);
        let lower = line.to_lowercase();
        let at = lower.find("press ")?;
        // The hint ends at a separator (`· Enter to open …`).
        let hint = lower[at + "press ".len()..]
            .split(['·', '|', ';', '(', ')'])
            .next()?
            .trim()
            .trim_end_matches(['.', ','])
            .to_string();
        let mut options = Vec::new();
        let mut keys = Vec::new();
        for part in hint.split(" or ") {
            let part = part.trim().trim_start_matches("press ").trim();
            let (key, rest) = part.split_once(' ')?;
            let verb = rest.trim().strip_prefix("to ")?.trim();
            let mut chars = key.chars();
            let k = chars.next()?;
            if chars.next().is_some() || !k.is_ascii_alphanumeric() || verb.is_empty() {
                return None;
            }
            let mut label: Vec<char> = verb.chars().collect();
            label[0] = label[0].to_ascii_uppercase();
            options.push(label.into_iter().collect::<String>());
            keys.push(k.to_string());
        }
        (options.len() >= 2).then_some((i, options, keys))
    })
}

/// Most blocks of footer lines between an unnumbered menu and its hint.
const MAX_FOOTERS: usize = 3;
/// Most lines in one such footer block.
const MAX_FOOTER_LINES: usize = 2;

/// Longest label an unnumbered choice row may have; a longer line is text.
const MAX_LABEL: usize = 100;

/// Whether a line is a menu's key hint: arrows to move, a key to select
/// (Kiro CLI `↑↓ to navigate · ↵ to select`, the Antigravity CLI
/// `↑/↓ Navigate · enter Confirm`), or IBM Bob's `Press Enter to confirm`.
fn nav_hint(line: &str) -> bool {
    let l = unframe(line).to_lowercase();
    let moves = l.contains("↑↓") || l.contains("↑/↓") || l.contains("navigate");
    let picks = l.contains("select") || l.contains('↵') || l.contains("confirm");
    (moves && picks) || l.starts_with("press enter to confirm")
}

/// Where a row's text starts, in characters, with frame characters counted
/// as padding, and whether a cursor mark is what starts it; then the column
/// its label starts at.
fn label_column(line: &str) -> Option<(bool, usize, &str)> {
    let lead = line
        .char_indices()
        .find(|(_, c)| !c.is_whitespace() && !FRAME.contains(c))
        .map(|(i, _)| i)?;
    let rest = &line[lead..];
    let (cursor, label) = match CURSORS.iter().find_map(|c| rest.strip_prefix(c)) {
        Some(after) if after.starts_with(' ') => (true, after.trim_start()),
        _ => (false, rest),
    };
    let col = line[..line.len() - label.len()].chars().count();
    let label = label
        .trim_end()
        .trim_end_matches(|c: char| FRAME.contains(&c))
        .trim_end();
    Some((cursor, col, label))
}

/// An unnumbered menu (Kiro CLI, IBM Bob): rows above the lowest key hint
/// near the bottom whose labels line up with the one the cursor is on
/// (`> Allow once` over `  Deny once`, `→ Approve Once` over
/// `  Reject`), with the cursor on exactly one of them. Lines above that do
/// not line up are what the prompt asks. Returns the first row's line, the
/// labels and the selected index.
fn unnumbered(lines: &[&str], near: &[usize]) -> Option<(usize, Vec<String>, usize)> {
    let hint = *near.iter().rev().find(|&&i| nav_hint(lines[i]))?;
    // The choices are the nearest block above the hint with a cursor row.
    // Short footer blocks between them and the hint are skipped: Bob draws
    // `↑↓ (1/4)` and `Wait for input after execution: No (Tab to toggle)`
    // there.
    let mut end = hint;
    let mut found = None;
    for _ in 0..=MAX_FOOTERS {
        // Skip the frame or blank lines above.
        while end > 0 && blank(lines[end - 1]) {
            end -= 1;
        }
        let mut block = end;
        while block > 0 && !blank(lines[block - 1]) {
            block -= 1;
        }
        if block == end {
            return None;
        }
        let rows: Vec<(bool, usize, &str)> = lines[block..end]
            .iter()
            .map(|l| label_column(l))
            .collect::<Option<_>>()?;
        if rows.iter().any(|r| r.0) {
            found = Some((block, rows));
            break;
        }
        if rows.len() > MAX_FOOTER_LINES {
            return None;
        }
        end = block;
    }
    let (block, rows) = found?;
    let mut cursors = rows.iter().enumerate().filter(|(_, r)| r.0);
    let (at, &(_, col, _)) = cursors.next()?;
    if cursors.next().is_some() {
        return None;
    }
    let lines_up = |r: &(bool, usize, &str)| r.1 == col;
    let mut first = at;
    while first > 0 && lines_up(&rows[first - 1]) {
        first -= 1;
    }
    let mut last = at;
    while last + 1 < rows.len() && lines_up(&rows[last + 1]) {
        last += 1;
    }
    let mut options = Vec::new();
    for r in &rows[first..=last] {
        if r.2.is_empty() || r.2.chars().count() > MAX_LABEL {
            return None;
        }
        options.push(r.2.to_string());
    }
    (options.len() >= 2).then_some(())?;
    Some((block + first, options, at - first))
}

/// Whether a decision key is a screen prompt's.
pub fn is_prompt_key(key: &str) -> bool {
    key.starts_with(KEY_PREFIX)
}

const KEY_PREFIX: &str = "screen-";

/// FNV-1a: a hash that stays the same across builds, so a prompt still on
/// screen after a daemon restart keeps its key.
fn fnv(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in bytes {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

#[cfg(test)]
mod tests {
    use super::*;

    const CLAUDE: &str = "\
⏺ Bash(rm -rf build && make)
  ⎿  Running…

────────────────────────────────────────────
 Bash command

   rm -rf build && make
   Clean and rebuild

 Do you want to proceed?
 ❯ 1. Yes
   2. Yes, and don't ask again for rm commands in /tmp/wt
   3. No, and tell Claude what to do differently (esc)
";

    const BOB: &str = "\
✦ I'll run the evaluation script now.

╭──────────────────────────────────────────────────────────────╮
│ ?  Shell python3 pipeline/eval.py --split test               │
│                                                              │
│ Allow execution of: 'python3'?                               │
│                                                              │
│ ● 1. Yes, allow once                                         │
│   2. Yes, allow always ...                                   │
│   3. No, suggest changes (esc)                               │
│                                                              │
╰──────────────────────────────────────────────────────────────╯
";

    const CODEX: &str = "\
  Would you like to run the following command?

  $ cargo test -p quarkd

› 1. Yes, proceed (y)
  2. Yes, and don't ask again for this command (a)
  3. No, and tell Codex what to do differently (esc)

  Press enter to confirm or esc to cancel
";

    // Kiro CLI 3.3.0 (V3 UI) asking to run a shell command, captured from a
    // 160-column tmux pane on Matt's Mac (2026-11-16); rules shortened.
    const KIRO: &str = "\
  Run the shell command `ls -la` in this folder and tell me what you see.

↓ Shell ls -la
    ╰ description=List files in the current folder, cwd=/private/tmp/kiro-prompt-capture, run_in_background=false

────────────────────────────────────────────────────────────
 List files in the current folder requires approval
 shell → ls -la

 > Allow once                                         
   Deny once
   Create allow rule to approve future similar actions
   Create deny rule to block future similar actions
────────────────────────────────────────────────────────────
 esc to close · ↑↓ to navigate · ↵ to select · Tab to edit
";

    // IBM Bob 2.1.0's first run, captured in a 120-column tmux pane
    // (2026-12-14): its license agreement, answered with y or n.
    const BOB_LICENSE: &str = "\
                           Users should independently verify accuracy of AI-generated content.
   ────────────────────────────────────────────────────────────────────────────────────────────
   IBM License Agreement
   Select a license file and press Enter to open it in your system's default viewer.
   ────────────────────────────────────────────────────────────────────────────────────────────
   → IBM License
     Non-IBM License
     Notices
     ↑↓ (1/3)
   Press Enter to open the selected license file
   Press y to accept or n to decline · Enter to open the selected file
   ────────────────────────────────────────────────────────────────────────────────────────────
";

    #[test]
    fn reads_a_prompt_answered_by_a_key() {
        let p = detect(BOB_LICENSE).unwrap();
        assert_eq!(p.options, ["Accept", "Decline"]);
        assert_eq!(p.keys, ["y", "n"]);
        assert!(
            p.context.iter().any(|l| l == "IBM License Agreement"),
            "{:?}",
            p.context
        );
        assert_eq!(p.choice("1"), Ok(0));
        assert_eq!(p.choice("decline"), Ok(1));
        // A menu is still read by its cursor, with no keys.
        assert!(detect(CLAUDE).unwrap().keys.is_empty());
        // "Press Enter to …" alone names no key choice.
        assert!(detect("Done.\n\n Press Enter to continue\n").is_none());
    }

    #[test]
    fn reads_kiros_unnumbered_menu() {
        let k = detect(KIRO).unwrap();
        assert_eq!(
            k.options,
            [
                "Allow once",
                "Deny once",
                "Create allow rule to approve future similar actions",
                "Create deny rule to block future similar actions"
            ]
        );
        assert_eq!(k.selected, 0);
        assert_eq!(
            k.context[k.context.len() - 2..],
            [
                "List files in the current folder requires approval",
                "shell → ls -la"
            ]
        );
        assert_eq!(k.choice("2"), Ok(1));
        // The cursor on another row is the same prompt.
        let moved = KIRO
            .replace(" > Allow once", "   Allow once")
            .replace("   Deny once", " > Deny once");
        assert_eq!(detect(&moved).unwrap().selected, 1);
        assert_eq!(detect(&moved).unwrap().key, k.key);
    }

    // The Antigravity CLI 1.5.13 asking before an MCP tool call (agy run
    // without --dangerously-skip-permissions), from a 140-column tmux pane
    // on Matt's Mac (2026-11-20).
    const AGY: &str = "\
● Called 1 MCP tool (quark-coordinator/fleet) (ctrl+o to expand)
MCP
────────────────────────────────────────────────────────────
quark-coordinator/fleet
Allow calling this tool?
> 1. Yes, allow tool call
  2. Yes, and always allow tool 'quark-coordinator/fleet' in this conversation
  3. Yes, and always allow tool 'quark-coordinator/fleet' (Persist to settings.json)
  4. No, deny tool call
  5. No, and always deny tool 'quark-coordinator/fleet' in this conversation
  6. No, and always deny tool 'quark-coordinator/fleet' (Persist to settings.json)
  ↑/↓ Navigate · tab Amend
esc to cancel                                                                                                    auto · Gemini 4 Neon · high
";

    #[test]
    fn reads_agys_numbered_menu() {
        let a = detect(AGY).unwrap();
        assert_eq!(a.options.len(), 6);
        assert_eq!(a.options[0], "Yes, allow tool call");
        assert_eq!(a.options[3], "No, deny tool call");
        assert_eq!(a.selected, 0);
        assert!(
            a.context.iter().any(|l| l == "Allow calling this tool?"),
            "{:?}",
            a.context
        );
        assert_eq!(a.choice("4"), Ok(3));
        // agy's idle prompt box, `> ` and a hint, is no menu.
        assert!(detect("> Auto mode: edits & safe commands auto-approved (shift+tab to cycle)\n? for shortcuts").is_none());
    }

    // The Antigravity CLI's folder trust question, unnumbered, from a
    // worker on Matt's Mac (2026-11-29).
    const AGY_TRUST: &str = "\
Accessing workspace:

/Users/msanchez/.treehouse/selah-db47d6/1/selah

Do you trust the contents of this project?

Antigravity CLI requires permission to read, edit, and execute files here.

> Yes, I trust this folder
  No, exit

  ↑/↓ Navigate · enter Confirm
                                                          auto · Gemini 4 Neon · high
";

    #[test]
    fn reads_agys_trust_question() {
        let a = detect(AGY_TRUST).unwrap();
        assert_eq!(a.options, ["Yes, I trust this folder", "No, exit"]);
        assert_eq!(a.selected, 0);
        assert!(
            a.context
                .iter()
                .any(|l| l == "Do you trust the contents of this project?"),
            "{:?}",
            a.context
        );
        assert_eq!(a.choice("2"), Ok(1));
        let moved = AGY_TRUST
            .replace("> Yes, I trust", "  Yes, I trust")
            .replace("  No, exit", "> No, exit");
        assert_eq!(detect(&moved).unwrap().selected, 1);
    }

    // IBM Bob 2.1 asking to run a command outside its workspace, from the
    // coordinator pane on Matt's Mac (2026-11-17).
    const BOB_2_1: &str = "\
 Relaunch (quark-coordinator) (failed) 0.2s
 Error from tool mcp__quark-coordinator__relaunch: invalid request: task gluon-6j7 is done
  Execute Command
  Command:          git worktree list
  Approve commands: [git]
  ⚠ This operation affects files outside the workspace
  → Approve Once
    Always Allow Command for task
    Reject
    Block Outside Workspace
  Press Enter to confirm
";

    /// Bob 2.1's dialog as `capture-pane -p` reads it on a 120 column pane.
    const BOB_2_1_PANE: &str = "\
 /Users/msanchez/.quark/workers/prj_01a18e36f116723d9dd5d3d1af2d981b/gluon-6j7-findings-http-list-endpoint-an
 1 file

 List Files in /Users/msanchez/.quark/workers/prj_01a18e36f116723d9dd5d3d1af2d981b/gluon-6j7-findings-http-list-endpoint
-(completed)0.1s
 an/2c68fb43cb5e48139c9a15925d33d75d
 2 files




  ────────────────────────────────────────────────────────────────────────────────────────────────────────────────────
  Execute Command
  ────────────────────────────────────────────────────────────────────────────────────────────────────────────────────
  Command:          git branch -a
  Approve commands:
  ┌───┐
  │git│
  └───┘

  ⚠ This operation affects files outside the workspace
  → Approve Once
    Always Allow Command for task
    Reject
    Block Outside Workspace

    ↑↓ (1/4)

  Wait for input after execution: No (Tab to toggle)

  Press Enter to confirm

  ────────────────────────────────────────────────────────────────────────────────────────────────────────────────────



";

    #[test]
    fn reads_bobs_dialog_as_the_pane_draws_it() {
        let b = detect(BOB_2_1_PANE).expect("a prompt");
        assert_eq!(
            b.options,
            [
                "Approve Once",
                "Always Allow Command for task",
                "Reject",
                "Block Outside Workspace"
            ]
        );
        assert_eq!(b.selected, 0);
        assert_eq!(
            b.context.last().map(String::as_str),
            Some("⚠ This operation affects files outside the workspace")
        );
        // The cursor moved: the same prompt, one row down.
        let moved = BOB_2_1_PANE
            .replace("  → Approve Once", "    Approve Once")
            .replace("    Reject", "  → Reject");
        let m = detect(&moved).expect("a prompt");
        assert_eq!(m.selected, 2);
        assert_eq!(m.key, b.key);
        // Text above a hint with no cursor anywhere near is not a menu.
        let gone = BOB_2_1_PANE.replace("  → Approve Once", "    Approve Once");
        assert!(detect(&gone).is_none());
    }

    #[test]
    fn reads_bobs_unnumbered_menu() {
        let b = detect(BOB_2_1).unwrap();
        assert_eq!(
            b.options,
            [
                "Approve Once",
                "Always Allow Command for task",
                "Reject",
                "Block Outside Workspace"
            ]
        );
        assert_eq!(b.selected, 0);
        assert_eq!(
            b.context.last().map(String::as_str),
            Some("⚠ This operation affects files outside the workspace")
        );
        let moved = BOB_2_1
            .replace("  → Approve Once", "    Approve Once")
            .replace("    Reject", "  → Reject");
        let m = detect(&moved).unwrap();
        assert_eq!(m.selected, 2);
        assert_eq!(m.key, b.key);
        // Without the hint it is output.
        assert!(detect(&BOB_2_1.replace("  Press Enter to confirm", "  done")).is_none());
    }

    #[test]
    fn an_unnumbered_list_needs_the_key_hint() {
        // Quoted output with a `>` line is not a menu.
        let no_hint = KIRO.replace(
            " esc to close · ↑↓ to navigate · ↵ to select · Tab to edit",
            " done",
        );
        assert!(detect(&no_hint).is_none());
        // Nor is a hint over rows with no cursor, or two.
        assert!(detect(&KIRO.replace(" > Allow once", "   Allow once")).is_none());
        assert!(detect(&KIRO.replace("   Deny once", " > Deny once")).is_none());
    }

    #[test]
    fn reads_each_agents_permission_prompt() {
        let c = detect(CLAUDE).unwrap();
        assert_eq!(c.options.len(), 3);
        assert_eq!(c.options[0], "Yes");
        assert_eq!(c.selected, 0);
        assert!(c.context.iter().any(|l| l.contains("rm -rf build && make")));
        assert_eq!(c.context.last().unwrap(), "Do you want to proceed?");

        let b = detect(BOB).unwrap();
        assert_eq!(
            b.options,
            [
                "Yes, allow once",
                "Yes, allow always ...",
                "No, suggest changes (esc)"
            ]
        );
        assert!(b
            .context
            .iter()
            .any(|l| l == "Allow execution of: 'python3'?"));
        assert!(b.context.iter().all(|l| !l.contains('│')));

        let x = detect(CODEX).unwrap();
        assert_eq!(x.options[0], "Yes, proceed (y)");
        assert_eq!(x.selected, 0);
    }

    #[test]
    fn the_cursor_row_is_the_selected_choice() {
        let s = CLAUDE
            .replace(" ❯ 1. Yes", "   1. Yes")
            .replace("   2. Yes, and don't", " ❯ 2. Yes, and don't");
        assert_eq!(detect(&s).unwrap().selected, 1);
        // The key is the prompt's, not the cursor's.
        assert_eq!(detect(&s).unwrap().key, detect(CLAUDE).unwrap().key);
    }

    #[test]
    fn ordinary_output_is_not_a_prompt() {
        // A numbered list with no cursor.
        assert!(detect("Plan:\n1. Read the code\n2. Fix it\n3. Test\n").is_none());
        // A composer whose text starts with a number.
        assert!(detect("❯ 1. first step\n").is_none());
        assert!(detect("> Fix the parser.\n❯ \n1. first step").is_none());
        assert!(detect("❯ 12 tests passed\n  13 failed\n").is_none());
        // A menu the agent scrolled past.
        let mut s = CLAUDE.to_string();
        s.push_str(&"output line\n".repeat(20));
        assert!(detect(&s).is_none());
    }

    #[test]
    fn different_prompts_have_different_keys() {
        let other = CLAUDE.replace("rm -rf build && make", "git push --force");
        assert_ne!(detect(&other).unwrap().key, detect(CLAUDE).unwrap().key);
        assert!(detect(CLAUDE).unwrap().key.starts_with("screen-"));
    }

    #[test]
    fn answers_name_a_choice() {
        let p = detect(BOB).unwrap();
        assert_eq!(p.choice("1"), Ok(0));
        assert_eq!(p.choice(" 2. "), Ok(1));
        assert_eq!(p.choice("3) no"), Ok(2));
        assert_eq!(p.choice("yes, allow once"), Ok(0));
        assert_eq!(p.choice("No"), Ok(2));
        // Ambiguous, or out of range.
        assert!(p.choice("Yes").is_err());
        assert!(p.choice("4").is_err());
        assert!(p
            .choice("approve it")
            .unwrap_err()
            .contains("1. Yes, allow once"));
    }

    #[test]
    fn a_permission_request_asks_with_the_harnesses_choices() {
        let p = permission("per_1", true);
        assert_eq!(p.key, "opencode-perm-per_1");
        assert!(is_permission_key(&p.key));
        assert!(is_permission_hold_id(&p.key));
        assert!(is_permission_hold_id("fix-login:opencode-perm-per_1"));
        assert!(is_permission_hold_id("a:b:opencode-perm-per_1"));
        assert!(!is_permission_hold_id("fix-login:flag"));
        // A task named after the prefix is still an ordinary question.
        assert!(!is_permission_hold_id("opencode-perm-fix:database"));
        assert!(!is_permission_hold_id("opencode-perm")); // no trailing `-<id>`
        assert_eq!(p.decisions, ["once", "always", "reject"]);
        assert!(p.options[1].starts_with("Allow always"));
        assert!(p.options[1].contains("saves an approval for this project"));
        assert_eq!(p.decision("1"), Ok("once"));
        assert_eq!(p.decision("1."), Ok("once"));
        assert_eq!(p.decision("1. Allow once"), Ok("once"));
        assert_eq!(p.decision("2"), Ok("always"));
        assert_eq!(p.decision("2. Allow always"), Ok("always"));
        assert_eq!(p.decision("Allow always"), Ok("always"));
        assert_eq!(p.decision("3"), Ok("reject"));
        assert_eq!(p.decision("Reject"), Ok("reject"));
        assert_eq!(p.decision("reject"), Ok("reject"));
        assert_eq!(p.decision("  \"Allow once.\"  "), Ok("once"));
        assert_eq!(p.decision("'2.'"), Ok("always"));
        // The exact full label of the `always` choice works too.
        assert_eq!(p.decision(&p.options[1]), Ok("always"));
        // Anything else is refused: a prefix, a sentence naming a
        // choice, a question, a negation.
        for refused in [
            "allow",
            "maybe",
            "I won't allow once",
            "I cannot allow once",
            "Rather than allow once, reject it",
            "Should I allow once?",
            "You can't allow always here",
            "Do not under any circumstances allow always",
            "Please disallow always",
            "They answered: Allow once",
            "1. Reject",
            "4",
        ] {
            assert!(p.decision(refused).is_err(), "{refused} must be refused");
        }
        assert!(p.decision("0").unwrap_err().contains("1. Allow once"));
        let q = p.question("read", &["*.env".to_string()]);
        assert!(q.starts_with("My terminal shows a prompt waiting for a keypress"));
        assert!(q.contains("OpenCode asks before: read"));
        assert!(q.contains("*.env"));
        assert!(q.contains("\n1. Allow once\n2. Allow always"));
        assert!(q.contains("sends it to OpenCode"));

        // Without `save` patterns OpenCode offers no `always`.
        let no_save = permission("per_2", false);
        assert_eq!(no_save.options.len(), 2);
        assert_eq!(no_save.decision("1"), Ok("once"));
        assert_eq!(no_save.decision("1. Allow once"), Ok("once"));
        assert_eq!(no_save.decision("Allow once"), Ok("once"));
        assert_eq!(no_save.decision("2"), Ok("reject"));
        assert_eq!(no_save.decision("Reject"), Ok("reject"));
        assert!(no_save.decision("3").is_err());
        assert!(no_save.decision("always").is_err());
        assert!(no_save.decision("allow").is_err());
    }

    #[test]
    fn rewritten_permission_options_map_by_short_name() {
        let original: &[&'static str] = &["once", "always", "reject"];
        let labels = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        // Reordered, renamed with annotations, one dropped.
        assert_eq!(
            map_permission_options(
                &labels(&["Reject (recommended)", "Allow once — reads .env this time"]),
                original
            ),
            Ok(vec!["reject", "once"])
        );
        assert_eq!(
            map_permission_options(
                &labels(&[
                    "Allow always: saves for the project",
                    "Reject",
                    "Allow once"
                ]),
                original
            ),
            Ok(vec!["always", "reject", "once"])
        );
        // Duplicated, extra, `always` not offered, no Reject.
        for bad in [
            vec!["Reject", "reject"],
            vec!["Reject", "Deny it"],
            vec!["Allow always", "Reject"],
            vec!["Allow once", "Allow always"],
            vec!["Allow once"],
            vec![],
        ] {
            assert!(
                map_permission_options(&labels(&bad), &["once", "reject"]).is_err(),
                "{bad:?} must be refused"
            );
        }
        // A longer word or a sentence never maps, however plainly worded.
        for bad in [
            "Allow once is not safe: reject",
            "Rejecting is wrong, allow",
            "Reject is wrong",
            "Allow onces",
            "Reject —",
        ] {
            assert_eq!(decision_for_label(bad), None, "{bad} must not map");
        }
        assert_eq!(decision_for_label("Allow once."), Some("once"));
        assert_eq!(decision_for_label("Reject (recommended)"), Some("reject"));
        assert_eq!(decision_for_label("reject"), Some("reject"));
        assert_eq!(decision_for_label("Allow always — saves"), Some("always"));
        // The original question's own list maps back to itself.
        let p = permission("per_9", true);
        assert_eq!(
            permission_original_decisions(&p.question("read", &[])),
            Some(vec!["once", "always", "reject"])
        );
        let no_save = permission("per_10", false);
        assert_eq!(
            permission_original_decisions(&no_save.question("read", &[])),
            Some(vec!["once", "reject"])
        );
    }

    #[test]
    fn a_permission_question_truncates_untrusted_resources() {
        let long = "x".repeat(300);
        let p = permission("per_3", false);
        let q = p.question(
            "read",
            &[
                long.clone(),
                "a".into(),
                "b".into(),
                "c".into(),
                "d".into(),
                "e".into(),
                "f".into(),
            ],
        );
        assert!(!q.contains(&long));
        assert!(q.contains(&format!("{}…", "x".repeat(200))));
        assert!(q.contains("… and 2 more"));
        assert!(!q.contains("\nf"));
    }

    #[test]
    fn the_question_lists_the_choices() {
        let q = detect(BOB).unwrap().question();
        assert!(q.contains("Allow execution of: 'python3'?"));
        assert!(q.contains("\n1. Yes, allow once\n2. Yes, allow always ..."));
    }

    fn field(
        key: &str,
        ty: &str,
        options: &[(&str, &str)],
        custom: bool,
    ) -> quark_core::worker::FormField {
        quark_core::worker::FormField {
            key: key.into(),
            title: key.into(),
            description: String::new(),
            field_type: ty.into(),
            options: options
                .iter()
                .map(|(value, label)| quark_core::worker::FormOption {
                    value: value.to_string(),
                    label: label.to_string(),
                    description: String::new(),
                })
                .collect(),
            required: true,
            custom,
            min: None,
            max: None,
            min_length: None,
            max_length: None,
            pattern: None,
            min_items: None,
            max_items: None,
            url: None,
        }
    }

    #[test]
    fn form_answers_are_checked_against_the_fields() {
        let fields = vec![
            field("q0", "string", &[("a", "Approve"), ("r", "Reject")], false),
            field("q1", "multiselect", &[("x", "X"), ("y", "Y")], false),
            field("q2", "string", &[], true),
        ];
        let ok =
            build_form_answer(&fields, r#"{"q0":"Approve","q1":["X","Y"],"q2":"free"}"#).unwrap();
        assert_eq!(ok["q0"], "a");
        assert_eq!(ok["q1"], serde_json::json!(["x", "y"]));
        // A choice the form did not offer is refused, not guessed.
        assert!(build_form_answer(&fields, r#"{"q0":"Maybe","q1":["X"],"q2":"f"}"#).is_err());
        // Free text only where custom allows it.
        assert!(
            build_form_answer(&fields, r#"{"q0":"Approve","q1":["X"],"q2":"f","q3":"x"}"#).is_err()
        );
        // Missing a required field is refused.
        assert!(build_form_answer(&fields, r#"{"q0":"Approve","q1":["X"]}"#).is_err());
        // A single-field form takes the label alone.
        let one = vec![field("q0", "string", &[("a", "Approve")], false)];
        assert_eq!(build_form_answer(&one, "Approve").unwrap()["q0"], "a");
        assert!(build_form_answer(&one, "second").is_err());
        // Numbers and booleans take their own types, within min/max.
        let mut n = field("n", "integer", &[], false);
        n.min = Some(serde_json::json!(1).as_number().unwrap().clone());
        n.max = Some(serde_json::json!(10).as_number().unwrap().clone());
        assert_eq!(build_form_answer(&[n.clone()], "5").unwrap()["n"], 5);
        assert!(build_form_answer(&[n.clone()], "0").is_err());
        assert!(build_form_answer(&[n], "2.5").is_err());
        let b = field("b", "boolean", &[], false);
        assert_eq!(build_form_answer(&[b], "true").unwrap()["b"], true);
        // Empty text for a required field is refused.
        assert!(build_form_answer(&one, r#"{"q0": ""}"#).is_err());
        // Two options with one label cannot be told apart by it.
        let dup = vec![field("q0", "string", &[("1", "Yes"), ("2", "Yes")], false)];
        assert!(build_form_answer(&dup, "Yes").is_err());
        assert_eq!(build_form_answer(&dup, "2").unwrap()["q0"], "2");
    }

    #[test]
    fn form_answers_use_open_code_field_names_and_bounds() {
        // minimum/maximum are OpenCode's names; the plugin now sends
        // them, and build_form_answer honours them.
        let mut n = field("n", "number", &[], false);
        n.min = Some(serde_json::json!(1).as_number().unwrap().clone());
        n.max = Some(serde_json::json!(10).as_number().unwrap().clone());
        assert!(build_form_answer(&[n.clone()], "inf").is_err());
        assert!(build_form_answer(&[n.clone()], "11").is_err());
        assert_eq!(
            build_form_answer(&[n], "5").unwrap()["n"],
            serde_json::json!(5.0)
        );
        // String length and pattern.
        let mut s = field("s", "string", &[], true);
        s.min_length = Some(2);
        s.max_length = Some(4);
        s.pattern = Some("^a+$".into());
        assert!(build_form_answer(&[s.clone()], "b").is_err());
        assert!(build_form_answer(&[s.clone()], "aaaaa").is_err());
        assert_eq!(build_form_answer(&[s], "aa").unwrap()["s"], "aa");
        // Multiselect item bounds and no empty items.
        let mut m = field("m", "multiselect", &[("x", "X"), ("y", "Y")], false);
        m.min_items = Some(2);
        m.max_items = Some(2);
        assert!(build_form_answer(&[m.clone()], r#"["x"]"#).is_err());
        assert!(build_form_answer(&[m.clone()], r#"["x",""]"#).is_err());
        assert_eq!(
            build_form_answer(&[m], r#"["x","y"]"#).unwrap()["m"],
            serde_json::json!(["x", "y"])
        );
        // A JavaScript lookahead Rust's regex cannot compile is
        // left to OpenCode, not a refusal of every answer.
        let mut js = field("j", "string", &[], true);
        js.pattern = Some(r"^a(?=b)$".into());
        assert_eq!(build_form_answer(&[js], "a").unwrap()["j"], "a");
        // A refusal names the limits.
        let mut bounded = field("b", "number", &[], false);
        bounded.min = Some(serde_json::json!(1).as_number().unwrap().clone());
        bounded.max = Some(serde_json::json!(10).as_number().unwrap().clone());
        let err = build_form_answer(&[bounded], "99").unwrap_err();
        assert!(err.contains("from 1 to 10"), "{err}");
        // External: the URL is shown, the field cannot be answered.
        let mut e = field("e", "external", &[], false);
        e.url = Some("https://example.test/approve".into());
        let q = form_question_with_dropped("T", &[e.clone()], false, &["gone".into()]);
        assert!(q.contains("https://example.test/approve"), "{q}");
        assert!(q.contains("left out"), "{q}");
        assert!(build_form_answer(&[e], "yes").is_err());
    }

    #[test]
    fn a_form_question_shows_each_key_and_how_to_answer() {
        let fields = vec![
            field("q0", "string", &[("a", "Approve")], false),
            field("q1", "string", &[("x", "X")], false),
        ];
        let q = form_question("Title?", &fields, false);
        assert!(q.contains("q0"));
        assert!(q.contains("q1"));
        assert!(q.contains("JSON"));
        assert!(!q.contains("```"));
    }
}

//! Reports (plain text / HTML) from page specs.

use crate::pages::Spec;

pub fn escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;").replace('\'', "&#x27;")
}

fn pad(s: &str, w: usize) -> String {
    let n = s.chars().count();
    if n >= w { s.to_string() } else { format!("{s}{}", " ".repeat(w - n)) }
}

pub fn spec_text(title: &str, spec: &Spec) -> String {
    let mut lines = vec![title.to_string(), "=".repeat(title.chars().count()), String::new()];
    match spec {
        Spec::Fields(sections) | Spec::Bench { sections, .. } => {
            for s in sections {
                let items = s.visible();
                if items.is_empty() {
                    continue;
                }
                lines.push(format!("[ {} ]", s.title));
                let width = items.iter().map(|(k, _)| k.chars().count()).max().unwrap_or(0);
                for (k, v) in items {
                    lines.push(format!("    {}  {}", pad(k, width), v.text()));
                }
                lines.push(String::new());
            }
        }
        Spec::Table { columns, rows, .. } => {
            let widths: Vec<usize> = columns
                .iter()
                .enumerate()
                .map(|(i, (c, _))| {
                    let longest = rows.iter().map(|r| r.cells[i].chars().count()).max().unwrap_or(0);
                    c.chars().count().max(longest).min(60)
                })
                .collect();
            lines.push(columns.iter().zip(&widths).map(|((c, _), w)| pad(c, *w)).collect::<Vec<_>>().join("  ").trim_end().to_string());
            lines.push(widths.iter().map(|w| "-".repeat(*w)).collect::<Vec<_>>().join("  "));
            for r in rows {
                lines.push(r.cells.iter().zip(&widths).map(|(v, w)| pad(v, *w)).collect::<Vec<_>>().join("  ").trim_end().to_string());
            }
            lines.push(String::new());
        }
    }
    lines.join("\n")
}

pub fn spec_html(title: &str, spec: &Spec) -> String {
    let e = escape;
    let mut out = vec![format!("<h2>{}</h2>", e(title))];
    match spec {
        Spec::Fields(sections) | Spec::Bench { sections, .. } => {
            out.push("<table class='f'>".into());
            for s in sections {
                let items = s.visible();
                if !items.is_empty() {
                    out.push(format!("<tr><th colspan=2>{}</th></tr>", e(&s.title)));
                    out.extend(items.iter().map(|(k, v)| format!("<tr><td>{}</td><td>{}</td></tr>", e(k), e(v.text()))));
                }
            }
            out.push("</table>".into());
        }
        Spec::Table { columns, rows, .. } => {
            out.push(format!("<table class='t'><tr>{}</tr>", columns.iter().map(|(c, _)| format!("<th>{}</th>", e(c))).collect::<String>()));
            out.extend(rows.iter().map(|r| format!("<tr>{}</tr>", r.cells.iter().map(|v| format!("<td>{}</td>", e(v))).collect::<String>())));
            out.push("</table>".into());
        }
    }
    out.join("\n")
}

pub fn html_head(title: &str, sub: &str) -> String {
    format!(
        r#"<!doctype html><html><head><meta charset="utf-8"><title>{title}</title>
<style>
body{{font:13px "Segoe UI",system-ui,sans-serif;margin:24px;color:#1a1a1a;background:#fff}}
h1{{font-size:20px}} h2{{font-size:16px;margin:28px 0 8px;border-bottom:2px solid #3992BF}}
table{{border-collapse:collapse;width:100%}} td,th{{padding:3px 8px;text-align:left;
vertical-align:top}} .f th{{background:#eeeeee;padding-top:8px}} .f td:first-child{{width:320px;
color:#555}} .t th{{background:#eeeeee}} .t tr:nth-child(even) td{{background:#f7f7f7}}
@media (prefers-color-scheme:dark){{body{{background:#1c1c1c;color:#eee}} .f th,.t th{{
background:#2c2c2c}} .t tr:nth-child(even) td{{background:#242424}} .f td:first-child{{
color:#aaa}}}}
</style></head><body><h1>{title}</h1><p>{sub}</p>
"#
    )
}

//! A guide session: every action becomes a step with a screenshot, like `src/guide.js`.

use serde_json::{Value, json};

use crate::clean::clean_text;

pub const MAX_STEPS: usize = 100;
const TITLE: usize = 200;
const TEXT: usize = 1000;

pub struct Shot {
    pub png: Option<Vec<u8>>,
    pub title: Option<String>,
    pub text: String,
    pub mark: Option<(f64, f64)>,
}

pub struct Note {
    pub title: Option<String>,
    pub text: String,
}

fn target_name(target: &Value) -> Option<String> {
    ["name", "text", "label", "testId", "role", "selector"]
        .into_iter()
        .find_map(|key| target[key].as_str())
        .map(str::to_owned)
}

pub fn step_title(verb: &str, target: &Value, extra: Option<&str>) -> String {
    let subject = target_name(target).map(|name| format!(" \"{}\"", clean_text(&name, 80)));
    let title = match extra {
        Some(value) => format!("Select \"{}\" in{}", clean_text(value, 60), subject.unwrap_or_else(|| " the list".to_owned())),
        None => format!("{verb}{}", subject.unwrap_or_default()),
    };
    title.chars().take(TITLE).collect()
}

pub fn page_title(url: &str) -> String {
    match url::Url::parse(url) {
        Ok(parsed) => {
            let path = if parsed.path() == "/" { "" } else { parsed.path() };
            format!("Go to {}{}{path}", parsed.host_str().unwrap_or_default(), parsed.port().map(|port| format!(":{port}")).unwrap_or_default())
                .chars()
                .take(TITLE)
                .collect()
        }
        Err(_) => "Go to a new page".to_owned(),
    }
}

fn unit(value: f64) -> f64 {
    (value.clamp(0.0, 1.0) * 1000.0).round() / 1000.0
}

pub fn mark_from(x: f64, y: f64, width: f64, height: f64, view: (f64, f64)) -> Option<(f64, f64)> {
    if view.0 <= 0.0 || view.1 <= 0.0 {
        return None;
    }
    let (cx, cy) = ((x + width / 2.0) / view.0, (y + height / 2.0) / view.1);
    if (0.0..=1.0).contains(&cx) && (0.0..=1.0).contains(&cy) { Some((unit(cx), unit(cy))) } else { None }
}

pub fn note_steps(shots: &[Shot]) -> Vec<Value> {
    let mut image = 0;
    shots
        .iter()
        .map(|shot| {
            let mut step = json!({ "text": clean_text(&shot.text, TEXT) });
            if shot.png.is_some() {
                step["image"] = json!(image);
                image += 1;
            } else {
                step["image"] = Value::Null;
            }
            if let Some(title) = &shot.title {
                step["title"] = json!(clean_text(title, TITLE));
            }
            if let Some((x, y)) = shot.mark {
                step["mark"] = json!({ "x": x, "y": y });
            }
            step
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn titles_name_the_target_the_way_a_person_reads_it() {
        assert_eq!(step_title("Click", &json!({ "role": "button", "name": "Save" }), None), "Click \"Save\"");
        assert_eq!(step_title("Type in", &json!({ "label": "Email" }), None), "Type in \"Email\"");
        assert_eq!(step_title("Click", &json!({ "testId": "pay" }), None), "Click \"pay\"");
        assert_eq!(step_title("Select", &json!({ "label": "Country" }), Some("Indonesia")), "Select \"Indonesia\" in \"Country\"");
        assert!(step_title("Click", &json!({ "name": "x".repeat(300), "role": "button" }), None).chars().count() < 100);
    }

    #[test]
    fn a_page_title_is_the_host_and_the_path_without_the_query() {
        assert_eq!(page_title("https://app.test/"), "Go to app.test");
        assert_eq!(page_title("https://app.test/orders?id=1"), "Go to app.test/orders");
        assert_eq!(page_title("http://127.0.0.1:8080/x"), "Go to 127.0.0.1:8080/x");
        assert_eq!(page_title("nonsense"), "Go to a new page");
    }

    #[test]
    fn a_mark_is_the_centre_of_the_element_inside_the_viewport() {
        assert_eq!(mark_from(100.0, 50.0, 200.0, 100.0, (1000.0, 500.0)), Some((0.2, 0.2)));
        assert_eq!(mark_from(2000.0, 50.0, 20.0, 20.0, (1000.0, 500.0)), None);
        assert_eq!(mark_from(0.0, 0.0, 10.0, 10.0, (0.0, 0.0)), None);
    }

    #[test]
    fn note_steps_number_only_the_steps_with_a_picture() {
        let shots = [
            Shot { png: Some(vec![1]), title: Some("Open".to_owned()), text: String::new(), mark: Some((0.5, 0.5)) },
            Shot { png: None, title: Some("Wait".to_owned()), text: "Give it a second".to_owned(), mark: None },
            Shot { png: Some(vec![2]), title: None, text: "No title".to_owned(), mark: None },
        ];
        assert_eq!(
            note_steps(&shots),
            vec![
                json!({ "image": 0, "text": "", "title": "Open", "mark": { "x": 0.5, "y": 0.5 } }),
                json!({ "image": null, "text": "Give it a second", "title": "Wait" }),
                json!({ "image": 1, "text": "No title" }),
            ]
        );
    }
}

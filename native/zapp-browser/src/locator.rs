//! An agent's `target` (`{ role, name? } | { testId } | { label } | { text } | { selector }`), checked like
//! `src/locator.js`, described the same way on the timeline, and resolved in the page by `RESOLVE_JS`.

use serde_json::Value;
use url::Url;

const KEYS: [&str; 5] = ["role", "testId", "label", "text", "selector"];

/// Returns which key finds the element, or the error `src/locator.js` would give.
pub fn check_target(target: &Value) -> Result<&'static str, String> {
    let shape = "target must be { role, name? }, { testId }, { label }, { text } or { selector }";
    let Some(map) = target.as_object() else { return Err(shape.to_owned()) };
    let given: Vec<&'static str> = KEYS.into_iter().filter(|key| map.contains_key(*key)).collect();
    if given.len() != 1 {
        let got = if given.is_empty() { "none of them".to_owned() } else { given.join(" and ") };
        return Err(format!("{shape}; got {got}"));
    }
    let key = given[0];
    let unknown: Vec<&str> = map.keys().map(String::as_str).filter(|name| *name != key && !(key == "role" && *name == "name")).collect();
    if !unknown.is_empty() {
        return Err(format!("{shape}; unexpected {}", unknown.join(", ")));
    }
    for (name, value) in map {
        if value.as_str().is_none_or(str::is_empty) {
            return Err(format!("target.{name} must be a non-empty string"));
        }
    }
    Ok(key)
}

/// How the step reads on the timeline, e.g. `getByRole("button", { name: "Save" })`.
pub fn describe_target(target: &Value) -> Result<String, String> {
    let quote = |value: &Value| value.to_string();
    Ok(match check_target(target)? {
        "role" => match target.get("name") {
            Some(name) => format!("getByRole({}, {{ name: {} }})", quote(&target["role"]), quote(name)),
            None => format!("getByRole({})", quote(&target["role"])),
        },
        "testId" => format!("getByTestId({})", quote(&target["testId"])),
        "label" => format!("getByLabel({})", quote(&target["label"])),
        "text" => format!("getByText({})", quote(&target["text"])),
        _ => format!("locator({})", quote(&target["selector"])),
    })
}

/// Only web pages: no file:, chrome:, data:, javascript: or about: (except about:blank).
pub fn check_url(value: &str) -> Result<(), String> {
    let url = Url::parse(value).map_err(|_| format!("{value} is not a valid absolute URL"))?;
    if !["http", "https"].contains(&url.scheme()) && value != "about:blank" {
        return Err(format!("Only http(s) URLs (or about:blank) are allowed, not {}:", url.scheme()));
    }
    Ok(())
}

/// `(target, mode)` evaluated in the page. Roles and names follow the usual implicit ARIA rules in a compact form;
/// matching is case-insensitive substring like Playwright's defaults.
/// - "mark": marks the single match with `data-zapp-target="1"`; returns the number of matches.
/// - "state": `{ count, visible, text }` of the single match.
pub const RESOLVE_JS: &str = r#"(target, mode) => {
  const norm = (s) => (s || '').replace(/\s+/g, ' ').trim()
  const has = (haystack, needle) => norm(haystack).toLowerCase().includes(norm(needle).toLowerCase())
  const visible = (el) => {
    if (!el.getClientRects().length) return false
    const style = getComputedStyle(el)
    return style.visibility !== 'hidden' && style.display !== 'none'
  }
  const implicit = (el) => {
    const tag = el.tagName.toLowerCase(), type = (el.getAttribute('type') || 'text').toLowerCase()
    if (tag === 'a' || tag === 'area') return el.hasAttribute('href') ? 'link' : null
    if (tag === 'button') return 'button'
    if (tag === 'input') {
      if (['button', 'submit', 'reset', 'image'].includes(type)) return 'button'
      if (['checkbox', 'radio'].includes(type)) return type
      if (type === 'range') return 'slider'
      if (type === 'number') return 'spinbutton'
      if (type === 'search') return 'searchbox'
      if (type === 'hidden') return null
      return el.hasAttribute('list') ? 'combobox' : 'textbox'
    }
    if (tag === 'textarea') return 'textbox'
    if (tag === 'select') return el.multiple || el.size > 1 ? 'listbox' : 'combobox'
    if (/^h[1-6]$/.test(tag)) return 'heading'
    return ({ img: 'img', ul: 'list', ol: 'list', li: 'listitem', nav: 'navigation', main: 'main', header: 'banner', footer: 'contentinfo',
      form: 'form', table: 'table', tr: 'row', td: 'cell', th: 'columnheader', dialog: 'dialog', option: 'option', article: 'article',
      aside: 'complementary', progress: 'progressbar' })[tag] || null
  }
  const role = (el) => (el.getAttribute('role') || '').split(' ')[0] || implicit(el)
  const labelName = (el) => {
    const by = el.getAttribute('aria-labelledby')
    if (by) {
      const text = by.split(/\s+/).map((id) => document.getElementById(id)).filter(Boolean).map((e) => norm(e.textContent)).join(' ')
      if (text) return text
    }
    const aria = el.getAttribute('aria-label')
    if (aria) return norm(aria)
    if (el.labels && el.labels.length) return norm([...el.labels].map((l) => l.textContent).join(' '))
    return ''
  }
  const name = (el) => {
    const label = labelName(el)
    if (label) return label
    const tag = el.tagName.toLowerCase(), type = el.type
    if (tag === 'img') return norm(el.getAttribute('alt'))
    if (tag === 'input') {
      if (['button', 'submit', 'reset'].includes(type)) return norm(el.value || (type === 'submit' ? 'Submit' : type === 'reset' ? 'Reset' : ''))
      if (type === 'image') return norm(el.alt)
      return norm(el.getAttribute('placeholder') || el.title)
    }
    if (tag === 'textarea' || tag === 'select') return norm(el.getAttribute('placeholder') || el.title)
    return norm(el.innerText || el.textContent) || norm(el.title)
  }
  const all = () => [...document.querySelectorAll('*')]
  let found
  if (target.role !== undefined) {
    found = all().filter((el) => role(el) === target.role && visible(el) && (target.name === undefined || has(name(el), target.name)))
  } else if (target.testId !== undefined) {
    found = [...document.querySelectorAll('[data-testid=' + JSON.stringify(target.testId) + ']')]
  } else if (target.label !== undefined) {
    found = all().filter((el) => labelName(el) && has(labelName(el), target.label))
  } else if (target.text !== undefined) {
    const skip = new Set(['SCRIPT', 'STYLE', 'HEAD', 'TITLE', 'META', 'NOSCRIPT', 'HTML'])
    const holds = (el) => !skip.has(el.tagName) && has(el.textContent, target.text)
    found = all().filter((el) => holds(el) && ![...el.children].some(holds))
    for (const el of document.querySelectorAll('input[type=button],input[type=submit]')) if (has(el.value, target.text) && !found.includes(el)) found.push(el)
  } else {
    found = [...document.querySelectorAll(target.selector)]
  }
  document.querySelectorAll('[data-zapp-target]').forEach((other) => other.removeAttribute('data-zapp-target'))
  if (mode === 'mark') {
    if (found.length === 1) found[0].setAttribute('data-zapp-target', '1')
    return found.length
  }
  const first = found[0]
  return { count: found.length, visible: first ? visible(first) : false, text: first ? norm(first.innerText || first.textContent) : '' }
}"#;

/// A compact accessibility tree, one `- role "name"` line per node, indented by depth.
pub const SNAPSHOT_JS: &str = r#"(() => {
  const norm = (s) => (s || '').replace(/\s+/g, ' ').trim()
  const visible = (el) => {
    if (el.getAttribute('aria-hidden') === 'true' || !el.getClientRects().length) return false
    const style = getComputedStyle(el)
    return style.visibility !== 'hidden' && style.display !== 'none'
  }
  const implicit = (el) => {
    const tag = el.tagName.toLowerCase(), type = (el.getAttribute('type') || 'text').toLowerCase()
    if (tag === 'a') return el.hasAttribute('href') ? 'link' : null
    if (tag === 'button') return 'button'
    if (tag === 'input') {
      if (['button', 'submit', 'reset', 'image'].includes(type)) return 'button'
      if (['checkbox', 'radio'].includes(type)) return type
      if (type === 'range') return 'slider'
      if (type === 'number') return 'spinbutton'
      if (type === 'search') return 'searchbox'
      return type === 'hidden' ? null : 'textbox'
    }
    if (tag === 'textarea') return 'textbox'
    if (tag === 'select') return 'combobox'
    if (/^h[1-6]$/.test(tag)) return 'heading'
    return ({ img: 'img', ul: 'list', ol: 'list', li: 'listitem', nav: 'navigation', main: 'main', header: 'banner', footer: 'contentinfo',
      form: 'form', table: 'table', tr: 'row', td: 'cell', th: 'columnheader', dialog: 'dialog', option: 'option' })[tag] || null
  }
  const name = (el) => {
    const by = el.getAttribute('aria-labelledby')
    if (by) return norm(by.split(/\s+/).map((id) => document.getElementById(id)).filter(Boolean).map((e) => e.textContent).join(' '))
    if (el.getAttribute('aria-label')) return norm(el.getAttribute('aria-label'))
    if (el.labels && el.labels.length) return norm([...el.labels].map((l) => l.textContent).join(' '))
    if (el.tagName === 'IMG') return norm(el.alt)
    if (el.tagName === 'INPUT' && ['button', 'submit', 'reset'].includes(el.type)) return norm(el.value)
    if (el.tagName === 'INPUT' || el.tagName === 'TEXTAREA') return norm(el.placeholder)
    return norm(el.innerText || el.textContent).slice(0, 80)
  }
  const LEAF = new Set(['button', 'link', 'heading', 'checkbox', 'radio', 'textbox', 'searchbox', 'combobox', 'option', 'img', 'slider', 'spinbutton', 'tab', 'menuitem', 'columnheader', 'cell'])
  const lines = []
  const walk = (el, depth) => {
    if (lines.length > 400 || ['SCRIPT', 'STYLE', 'NOSCRIPT', 'TEMPLATE'].includes(el.tagName) || !visible(el)) return
    const role = (el.getAttribute('role') || '').split(' ')[0] || implicit(el)
    let childDepth = depth
    if (role) {
      let line = '  '.repeat(depth) + '- ' + role
      const label = name(el)
      if (label) line += ' ' + JSON.stringify(label)
      if (role === 'heading') line += ' [level=' + (el.tagName[1] || el.getAttribute('aria-level')) + ']'
      if (el.checked) line += ' [checked]'
      if (el.disabled) line += ' [disabled]'
      if (['textbox', 'searchbox', 'spinbutton'].includes(role) && el.value && el.type !== 'password') line += ': ' + JSON.stringify(el.value.slice(0, 80))
      lines.push(line)
      if (LEAF.has(role)) return
      childDepth = depth + 1
    }
    for (const node of el.childNodes) {
      if (node.nodeType === 3) {
        const text = norm(node.textContent)
        if (text) lines.push('  '.repeat(childDepth) + '- text: ' + JSON.stringify(text.slice(0, 120)))
      } else if (node.nodeType === 1) walk(node, childDepth)
    }
  }
  walk(document.body, 0)
  const testIds = [...document.querySelectorAll('[data-testid]')].slice(0, 60).map((el) => ({
    testId: el.getAttribute('data-testid'), tag: el.tagName.toLowerCase(), text: (el.innerText || (el.type === 'password' ? '' : el.value) || '').trim().slice(0, 60),
  }))
  return { tree: lines, testIds, title: document.title }
})()"#;

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_target_needs_exactly_one_way_to_find_the_element() {
        assert!(check_target(&json!(null)).unwrap_err().starts_with("target must be"));
        assert!(check_target(&json!([])).unwrap_err().starts_with("target must be"));
        assert!(check_target(&json!({})).unwrap_err().ends_with("none of them"));
        assert!(check_target(&json!({ "testId": "a", "text": "b" })).unwrap_err().ends_with("got testId and text"));
        assert!(check_target(&json!({ "testId": "a", "name": "b" })).unwrap_err().ends_with("unexpected name"));
        assert!(check_target(&json!({ "role": "button", "extra": "x" })).unwrap_err().ends_with("unexpected extra"));
        assert!(check_target(&json!({ "testId": "" })).unwrap_err().contains("non-empty string"));
        assert!(check_target(&json!({ "testId": 3 })).unwrap_err().contains("non-empty string"));
        assert_eq!(check_target(&json!({ "role": "link", "name": "Home" })), Ok("role"));
    }

    #[test]
    fn targets_read_as_the_call_they_make() {
        assert_eq!(describe_target(&json!({ "role": "button", "name": "Save" })).unwrap(), r#"getByRole("button", { name: "Save" })"#);
        assert_eq!(describe_target(&json!({ "role": "heading" })).unwrap(), r#"getByRole("heading")"#);
        assert_eq!(describe_target(&json!({ "testId": "load" })).unwrap(), r#"getByTestId("load")"#);
        assert_eq!(describe_target(&json!({ "label": "Email" })).unwrap(), r#"getByLabel("Email")"#);
        assert_eq!(describe_target(&json!({ "text": "Welcome" })).unwrap(), r#"getByText("Welcome")"#);
        assert_eq!(describe_target(&json!({ "selector": "a[href]" })).unwrap(), r#"locator("a[href]")"#);
    }

    #[test]
    fn only_http_urls_and_about_blank_are_allowed() {
        for ok in ["http://127.0.0.1:3000/a", "https://zapp.test", "about:blank"] {
            assert!(check_url(ok).is_ok(), "{ok}");
        }
        for bad in ["data:text/html,<p>x</p>", "file:///etc/hosts", "javascript:alert(1)", "chrome://version", "about:srcdoc", "nonsense", ""] {
            assert!(check_url(bad).is_err(), "{bad}");
        }
    }
}

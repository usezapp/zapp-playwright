// Maps an agent's `target` to a Playwright locator:
//   { role, name? } | { testId } | { label } | { text } | { selector }

const KEYS = ['role', 'testId', 'label', 'text', 'selector']

export function checkTarget(target) {
  const shape = 'target must be { role, name? }, { testId }, { label }, { text } or { selector }'
  if (!target || typeof target !== 'object' || Array.isArray(target)) throw new Error(shape)
  const given = KEYS.filter((key) => target[key] !== undefined)
  if (given.length !== 1) throw new Error(`${shape}; got ${given.length ? given.join(' and ') : 'none of them'}`)
  const [key] = given
  const unknown = Object.keys(target).filter((name) => name !== key && !(key === 'role' && name === 'name'))
  if (unknown.length) throw new Error(`${shape}; unexpected ${unknown.join(', ')}`)
  for (const name of Object.keys(target)) {
    if (typeof target[name] !== 'string' || !target[name]) throw new Error(`target.${name} must be a non-empty string`)
  }
  return key
}

export function locatorFor(page, target) {
  switch (checkTarget(target)) {
    case 'role': return page.getByRole(target.role, target.name ? { name: target.name } : undefined)
    case 'testId': return page.getByTestId(target.testId)
    case 'label': return page.getByLabel(target.label)
    case 'text': return page.getByText(target.text)
    default: return page.locator(target.selector)
  }
}

// How the step reads on the timeline, e.g. getByRole('button', { name: 'Save' }).
export function describeTarget(target) {
  const quote = (value) => JSON.stringify(value)
  switch (checkTarget(target)) {
    case 'role': return `getByRole(${quote(target.role)}${target.name ? `, { name: ${quote(target.name)} }` : ''})`
    case 'testId': return `getByTestId(${quote(target.testId)})`
    case 'label': return `getByLabel(${quote(target.label)})`
    case 'text': return `getByText(${quote(target.text)})`
    default: return `locator(${quote(target.selector)})`
  }
}

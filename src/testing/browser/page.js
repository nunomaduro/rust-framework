// Runs in the page for each browser test step. The test calls it with an operation's name and
// arguments, and it returns `{ ok: value }` or `{ fail: message }`. It finds elements by the rules
// of Pest's `GuessLocator`, and checks assertions without waiting: the test retries them.
async (name, args) => {
  // Track whether an action started a navigation to another document. The Navigation API fires
  // `navigate` for each navigation, and `navigatesuccess` or `navigateerror` only for ones that
  // stay in the document, so the flag stays set until the next document replaces this one.
  const state = (window.__laravelBrowser ??= (() => {
    const state = { navigating: false, marks: 0 };
    if (window.navigation) {
      navigation.addEventListener('navigate', (event) => {
        if (!event.hashChange && !event.downloadRequest) state.navigating = true;
      });
      const settled = () => {
        state.navigating = false;
      };
      navigation.addEventListener('navigatesuccess', settled);
      navigation.addEventListener('navigateerror', settled);
    }
    return state;
  })());

  class Failure extends Error {}
  const fail = (message) => {
    throw new Failure(message);
  };

  const normalize = (text) => String(text ?? '').replace(/[\s\u200b]+/g, ' ').trim();
  const skipped = 'head, script, style, noscript, template';
  const isSkipped = (element) => element.matches(skipped);
  const textOf = (element, cache) => {
    if (cache.has(element)) return cache.get(element);
    let text = '';
    if (element instanceof HTMLInputElement && ['button', 'submit', 'reset'].includes(element.type)) {
      text = element.value;
    } else {
      for (const node of element.childNodes) {
        if (node.nodeType === Node.TEXT_NODE) text += node.nodeValue;
        else if (node.nodeType === Node.ELEMENT_NODE && !isSkipped(node)) text += textOf(node, cache);
      }
    }
    cache.set(element, text);
    return text;
  };

  // The elements in `roots` whose text matches, leaving out an element when one of its children
  // matches too, as Playwright's `getByText` does. Exact text is case-sensitive; other text is a
  // case-insensitive substring. Both compare text with its whitespace collapsed.
  const byText = (roots, needle, exact) => {
    const wanted = normalize(needle);
    const matches = exact
      ? (text) => normalize(text) === wanted
      : (text) => normalize(text).toLowerCase().includes(wanted.toLowerCase());
    const cache = new Map();
    const found = new Set();
    for (const root of roots) {
      for (const element of [root, ...root.querySelectorAll('*')]) {
        if (element.closest(skipped) || !matches(textOf(element, cache))) continue;
        const child = [...element.children].some((child) => !isSkipped(child) && matches(textOf(child, cache)));
        if (!child) found.add(element);
      }
    }
    return [...found];
  };

  // Pest's `Selector::isExplicit`: whether the string is a CSS selector rather than a name or text.
  const isCss = (selector) => {
    if (['#', '.', '[', 'internal:'].some((prefix) => selector.startsWith(prefix))) return true;
    if (selector.endsWith('[]')) return false;
    if (/[\[\]#>+~:*|^,=()]/.test(selector)) return true;
    return /\.[a-zA-Z_-][a-zA-Z0-9_-]*/.test(selector);
  };
  const quote = (value) => `"${String(value).replace(/\\/g, '\\\\').replace(/"/g, '\\"')}"`;
  const all = (css) => {
    try {
      return [...document.querySelectorAll(css)];
    } catch {
      return fail(`\`${css}\` isn't a valid CSS selector`);
    }
  };

  // Pest's `GuessLocator::for`: CSS, then `@name` for `data-testid` and `data-test`, then `id`,
  // then `name`, then the element whose visible text is exactly the selector.
  const find = (selector, value = null) => {
    const withValue = value === null ? '' : `[value=${quote(value)}]`;
    if (isCss(selector)) return all(selector + withValue);
    if (selector.startsWith('@')) {
      const id = quote(selector.replaceAll('@', ''));
      return all(`[data-testid=${id}]${withValue}, [data-test=${id}]${withValue}`);
    }
    for (const attribute of ['id', 'name']) {
      const found = all(`[${attribute}=${quote(selector)}]${withValue}`);
      if (found.length > 0) return found;
    }
    return value === null ? byText([document.documentElement], selector, true) : [];
  };

  const describe = (selector, value = null) =>
    value === null ? `\`${selector}\`` : `\`${selector}\` with the value \`${value}\``;
  // Pest reads a bare word, such as `h1`, as an id, name, or text. Say how to use it as CSS.
  const noMatch = (selector, value = null) => {
    let message = `no element matches ${describe(selector, value)}`;
    if (!isCss(selector) && !selector.startsWith('@')) {
      try {
        if (document.querySelector(selector) !== null) {
          message += `. A selector without CSS punctuation matches an id, a name, or text, not a tag: write \`:is(${selector})\` to use it as CSS`;
        }
      } catch {}
    }
    return fail(message);
  };
  const first = (selector, value = null) => find(selector, value)[0] ?? noMatch(selector, value);

  const isVisible = (element) => {
    const box = element.getBoundingClientRect();
    return box.width > 0 && box.height > 0 && getComputedStyle(element).visibility !== 'hidden';
  };
  const isDisabled = (element) => {
    if (element.getAttribute('aria-disabled') === 'true') return true;
    if (!['BUTTON', 'INPUT', 'SELECT', 'TEXTAREA', 'OPTION', 'OPTGROUP'].includes(element.nodeName)) return false;
    if (element.disabled) return true;
    const fieldset = element.closest('fieldset[disabled]');
    return fieldset !== null && !fieldset.querySelector(':scope > legend')?.contains(element);
  };
  const isFocused = (element) => element.getRootNode().activeElement === element;
  const inputValue = (element) =>
    element instanceof HTMLInputElement || element instanceof HTMLTextAreaElement || element instanceof HTMLSelectElement
      ? element.value
      : fail(`the element isn't an input, select, or text area, so it has no value`);
  const buttons = 'button, input[type=submit], input[type=button], input[type=reset], [role=button], a[href]';

  const actionable = {
    attached: [() => true, 'attached'],
    visible: [isVisible, 'visible'],
    enabled: [(element) => isVisible(element) && !isDisabled(element), 'visible and enabled'],
    editable: [
      (element) => isVisible(element) && !isDisabled(element) && !element.readOnly,
      'visible, enabled, and editable',
    ],
  };

  // A URL part matches a pattern in which `*` matches anything, as in Pest's URL assertions.
  const wildcard = (pattern, actual) =>
    new RegExp(`^${pattern.split('*').map((part) => part.replace(/[.*+?^${}()|[\]\\/]/g, '\\$&')).join('.*')}$`, 'u').test(actual);
  const url = () => new URL(location.href);
  const port = (url) => url.port || (url.protocol === 'https:' ? '443' : '80');
  const check = (passes, message) => (passes ? null : fail(message));

  const operations = {
    // Wait a moment for an action's navigation to start, then report whether one is under way.
    navigating: () =>
      new Promise((resolve) => setTimeout(() => setTimeout(() => resolve(state.navigating || document.readyState === 'loading'), 0), 0)),
    // Mark the first element that the action can use, so the action can find it with CSS.
    locate: (selector, value, need, press, keep) => {
      let found = find(selector, value);
      if (press) {
        const pressable = found.map((element) => element.closest(buttons)).filter((element) => element !== null);
        if (pressable.length > 0) found = pressable;
      }
      if (found.length === 0) noMatch(selector, value);
      const [usable, wanted] = actionable[need];
      const element = found.find(usable) ?? fail(`${found.length === 1 ? 'the element' : `none of the ${found.length} elements`} matching ${describe(selector, value)} ${found.length === 1 ? 'isn\'t' : 'is'} ${wanted}`);
      if (!keep) document.querySelectorAll('[data-laravel-browser]').forEach((marked) => marked.removeAttribute('data-laravel-browser'));
      const mark = String(++state.marks);
      element.setAttribute('data-laravel-browser', mark);
      return `[data-laravel-browser="${mark}"]`;
    },
    text: (selector) => first(selector).textContent ?? '',
    value: (selector) => inputValue(first(selector)),
    attribute: (selector, attribute) => first(selector).getAttribute(attribute),
    url: () => location.href,
    content: () => (document.doctype ? new XMLSerializer().serializeToString(document.doctype) : '') + document.documentElement.outerHTML,
    // Put the caret after the field's value, so typing adds to it.
    caretToEnd: (selector) => {
      const element = first(selector);
      element.focus();
      try {
        element.setSelectionRange(element.value.length, element.value.length);
      } catch {}
      return null;
    },
    // The center of the element, after scrolling it into view, for a click with another button.
    center: (selector) => {
      const element = first(selector);
      element.scrollIntoView({ block: 'center', inline: 'center' });
      const box = element.getBoundingClientRect();
      return [box.x + box.width / 2, box.y + box.height / 2];
    },
    setValue: (selector, value) => {
      const element = first(selector);
      element.value = value;
      element.dispatchEvent(new Event('input', { bubbles: true }));
      element.dispatchEvent(new Event('change', { bubbles: true }));
      return null;
    },

    title: (expected) => check(document.title === expected, `expected the page title to be \`${expected}\`, but it's \`${document.title}\``),
    titleContains: (expected) =>
      check(document.title.includes(expected), `expected the page title to contain \`${expected}\`, but it's \`${document.title}\``),
    see: (text) =>
      check(byText([document.documentElement], text, false).some(isVisible), `expected to see \`${text}\`, but it isn't on the page or isn't visible`),
    dontSee: (text) =>
      check(!byText([document.documentElement], text, false).some(isVisible), `expected not to see \`${text}\`, but it's on the page`),
    seeIn: (selector, text) => {
      const roots = find(selector);
      if (roots.length === 0) noMatch(selector);
      return check(byText(roots, text, false).some(isVisible), `expected to see \`${text}\` in ${describe(selector)}, but it isn't there or isn't visible`);
    },
    dontSeeIn: (selector, text) => {
      const roots = find(selector);
      if (roots.length === 0) noMatch(selector);
      return check(byText(roots, text, false).length === 0, `expected not to see \`${text}\` in ${describe(selector)}, but it's there`);
    },
    seeAnythingIn: (selector) =>
      check(normalize(first(selector).textContent) !== '', `expected ${describe(selector)} to contain some text, but it's empty`),
    seeNothingIn: (selector) => {
      const text = normalize(first(selector).textContent);
      return check(text === '', `expected ${describe(selector)} to be empty, but it contains \`${text}\``);
    },
    count: (selector, expected) => {
      const count = find(selector).length;
      return check(count === expected, `expected ${expected} elements to match ${describe(selector)}, but ${count} do`);
    },
    sourceHas: (code) => check(operations.content().includes(code), `expected the page source to contain \`${code}\`, but it doesn't`),
    sourceMissing: (code) => check(!operations.content().includes(code), `expected the page source not to contain \`${code}\`, but it does`),
    sourceInHas: (selector, code) =>
      check(first(selector).innerHTML.includes(code), `expected the source of ${describe(selector)} to contain \`${code}\`, but it doesn't`),
    sourceInMissing: (selector, code) =>
      check(!first(selector).innerHTML.includes(code), `expected the source of ${describe(selector)} not to contain \`${code}\`, but it does`),
    seeLink: (link) => check(find(link).some(isVisible), `expected to see the link ${describe(link)}, but it isn't on the page or isn't visible`),
    dontSeeLink: (link) => check(find(link).length === 0, `expected not to see the link ${describe(link)}, but it's on the page`),
    checked: (field) => check(first(field).checked === true, `expected ${describe(field)} to be checked, but it isn't`),
    notChecked: (field) => check(first(field).checked !== true, `expected ${describe(field)} not to be checked, but it is`),
    indeterminate: (field) => {
      const element = first(field);
      return check(element.checked !== true && element.indeterminate === true, `expected ${describe(field)} to be indeterminate, but it isn't`);
    },
    radioSelected: (field, value) =>
      check(first(field, value).checked === true, `expected the radio button ${describe(field, value)} to be selected, but it isn't`),
    radioNotSelected: (field) => {
      const radios = find(field);
      if (radios.length === 0) noMatch(field);
      return check(!radios.some((radio) => radio.checked === true), `expected no radio button in ${describe(field)} to be selected, but one is`);
    },
    selected: (field, value) => {
      const actual = inputValue(first(field));
      return check(actual === value, `expected \`${value}\` to be selected in ${describe(field)}, but \`${actual}\` is`);
    },
    notSelected: (field, value) =>
      check(inputValue(first(field)) !== value, `expected \`${value}\` not to be selected in ${describe(field)}, but it is`),
    hasValue: (field, value) => {
      const actual = inputValue(first(field));
      return check(actual === value, `expected ${describe(field)} to have the value \`${value}\`, but it has \`${actual}\``);
    },
    valueIsNot: (field, value) =>
      check(inputValue(first(field)) !== value, `expected ${describe(field)} not to have the value \`${value}\`, but it does`),
    hasAttribute: (selector, attribute, value) => {
      const actual = first(selector).getAttribute(attribute);
      return check(actual === value, `expected ${describe(selector)} to have \`${attribute}\` set to \`${value}\`, but it's ${actual === null ? 'missing' : `\`${actual}\``}`);
    },
    attributeMissing: (selector, attribute) => {
      const actual = first(selector).getAttribute(attribute);
      return check(actual === null, `expected ${describe(selector)} not to have \`${attribute}\`, but it's \`${actual}\``);
    },
    attributeContains: (selector, attribute, value) => {
      const actual = first(selector).getAttribute(attribute);
      return check(actual !== null && actual.includes(value), `expected \`${attribute}\` of ${describe(selector)} to contain \`${value}\`, but it's ${actual === null ? 'missing' : `\`${actual}\``}`);
    },
    attributeDoesntContain: (selector, attribute, value) => {
      const actual = first(selector).getAttribute(attribute);
      return check(actual === null || !actual.includes(value), `expected \`${attribute}\` of ${describe(selector)} not to contain \`${value}\`, but it's \`${actual}\``);
    },
    visible: (selector) => check(find(selector).some(isVisible), `expected ${describe(selector)} to be visible, but it isn't`),
    missing: (selector) => check(!find(selector).some(isVisible), `expected ${describe(selector)} not to be visible, but it is`),
    present: (selector) => check(find(selector).length > 0, `expected ${describe(selector)} to be on the page, but it isn't`),
    notPresent: (selector) => check(find(selector).length === 0, `expected ${describe(selector)} not to be on the page, but it is`),
    enabled: (field, press) => {
      const element = press ? document.querySelector(operations.locate(field, null, 'attached', true, true)) : first(field);
      return check(!isDisabled(element), `expected ${describe(field)} to be enabled, but it's disabled`);
    },
    disabled: (field, press) => {
      const element = press ? document.querySelector(operations.locate(field, null, 'attached', true, true)) : first(field);
      return check(isDisabled(element), `expected ${describe(field)} to be disabled, but it's enabled`);
    },
    focused: (selector) => check(find(selector).some(isFocused), `expected ${describe(selector)} to be focused, but it isn't`),
    notFocused: (selector) => check(!find(selector).some(isFocused), `expected ${describe(selector)} not to be focused, but it is`),

    urlIs: (expected) => {
      if (expected.startsWith('/')) return operations.pathIs(expected);
      const current = url();
      const actual = `${current.protocol}//${current.host}${current.pathname}`.replace(/\/+$/, '');
      return check(wildcard(expected, actual), `expected the URL to be \`${expected}\`, but it's \`${actual}\``);
    },
    schemeIs: (expected) => {
      const actual = url().protocol.replace(/:$/, '');
      return check(wildcard(expected, actual), `expected the scheme to be \`${expected}\`, but it's \`${actual}\``);
    },
    schemeIsNot: (expected) => check(url().protocol.replace(/:$/, '') !== expected, `expected the scheme not to be \`${expected}\`, but it is`),
    hostIs: (expected) => {
      const actual = url().hostname;
      return check(wildcard(expected, actual), `expected the host to be \`${expected}\`, but it's \`${actual}\``);
    },
    hostIsNot: (expected) => check(url().hostname !== expected, `expected the host not to be \`${expected}\`, but it is`),
    portIs: (expected) => {
      const actual = port(url());
      return check(wildcard(expected, actual), `expected the port to be \`${expected}\`, but it's \`${actual}\``);
    },
    portIsNot: (expected) => check(port(url()) !== expected, `expected the port not to be \`${expected}\`, but it is`),
    pathIs: (expected) => {
      const actual = url().pathname;
      return check(wildcard(expected, actual), `expected the path to be \`${expected}\`, but it's \`${actual}\``);
    },
    pathIsNot: (expected) => check(url().pathname !== expected, `expected the path not to be \`${expected}\`, but it is`),
    pathBeginsWith: (expected) => {
      const actual = url().pathname;
      return check(actual.startsWith(expected), `expected the path to begin with \`${expected}\`, but it's \`${actual}\``);
    },
    pathEndsWith: (expected) => {
      const actual = url().pathname;
      return check(actual.endsWith(expected), `expected the path to end with \`${expected}\`, but it's \`${actual}\``);
    },
    pathContains: (expected) => {
      const actual = url().pathname;
      return check(actual.includes(expected), `expected the path to contain \`${expected}\`, but it's \`${actual}\``);
    },
    queryStringHas: (name, value) => {
      const query = url().searchParams;
      if (!query.has(name)) fail(`expected the query string to have \`${name}\`, but the URL is \`${location.href}\``);
      const actual = query.get(name);
      return check(value === null || actual === value, `expected the query string's \`${name}\` to be \`${value}\`, but it's \`${actual}\``);
    },
    queryStringMissing: (name) =>
      check(!url().searchParams.has(name), `expected the query string not to have \`${name}\`, but the URL is \`${location.href}\``),
    fragmentIs: (expected) => {
      const actual = url().hash.replace(/^#/, '');
      return check(wildcard(expected, actual), `expected the fragment to be \`${expected}\`, but it's \`${actual}\``);
    },
    fragmentBeginsWith: (expected) => {
      const actual = url().hash.replace(/^#/, '');
      return check(actual.startsWith(expected), `expected the fragment to begin with \`${expected}\`, but it's \`${actual}\``);
    },
    fragmentIsNot: (expected) => check(url().hash.replace(/^#/, '') !== expected, `expected the fragment not to be \`${expected}\`, but it is`),
  };

  try {
    return { ok: (await operations[name](...args)) ?? null };
  } catch (error) {
    if (error instanceof Failure) return { fail: error.message };
    return { fail: `the page failed to run \`${name}\`: ${error}` };
  }
}

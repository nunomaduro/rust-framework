// Runs one operation of a browser test step, and returns `{ ok: value }` or `{ fail: message }`...
async (name, args) => {
  // A navigation to another document never settles, so the flag stays set until the page is replaced...
  const state = (window.__laravelBrowser ??= (() => {
    const state = { navigating: false, destination: null, since: 0, closing: false, left: null, marks: 0, active: true };
    // A link with a bare `download` attribute has a download request of `""`...
    navigation.addEventListener('navigate', (event) => {
      if (event.hashChange || event.downloadRequest !== null) return;
      state.navigating = true;
      state.destination = event.destination.url;
      state.since = Date.now();
    });
    const settled = () => {
      state.navigating = false;
    };
    navigation.addEventListener('navigatesuccess', settled);
    navigation.addEventListener('navigateerror', settled);
    // A page that `back` or `forward` restores from the back-forward cache keeps the flag its departure set...
    addEventListener('pageshow', (event) => {
      if (event.persisted) settled();
    });
    // A browser command that is running when its tab closes never gets an answer, and the browser answers no other
    // command for 30 seconds. So a window that may close itself only says so, and the driver closes its tab between
    // commands. A tab the test switched away from runs no command, and others, which the browser keeps open, close as
    // before...
    const close = window.close.bind(window);
    window.close = () => {
      if (!state.active || (opener === null && history.length > 1)) close();
      else state.closing = true;
    };
    return state;
  })());
  if (state.closing) return { closing: true };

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

  // The innermost elements whose text matches: exactly, or as a case-insensitive substring...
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

  const isCss = (selector) => {
    if (['#', '.', '['].some((prefix) => selector.startsWith(prefix))) return true;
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

  // CSS, then `@name` for `data-testid` and `data-test`, then `id`, then `name`, then exact text...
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

  // Content of a closed `<details>` keeps its box, but `checkVisibility` sees that it's skipped...
  const isVisible = (element) => {
    const box = element.getBoundingClientRect();
    return box.width > 0 && box.height > 0 && element.checkVisibility({ visibilityProperty: true });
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
  // A link by its CSS or `@name`, or else a link whose text is exactly `link`...
  const links = (link) => {
    if (isCss(link) || link.startsWith('@')) return find(link);
    const cache = new Map();
    return all('a, [role=link]').filter((element) => normalize(textOf(element, cache)) === normalize(link));
  };
  // Typing can't fill these inputs, so `fill` sets their value itself...
  const untypeable = ['date', 'datetime-local', 'month', 'week', 'time', 'color', 'range'];

  const actionable = {
    attached: [() => true, 'attached'],
    visible: [isVisible, 'visible'],
    enabled: [(element) => isVisible(element) && !isDisabled(element), 'visible and enabled'],
    editable: [
      (element) => isVisible(element) && !isDisabled(element) && !element.readOnly,
      'visible, enabled, and editable',
    ],
  };

  const usable = (selector, value, need, press) => {
    let found = find(selector, value);
    if (press) {
      const pressable = found.map((element) => element.closest(buttons)).filter((element) => element !== null);
      if (pressable.length > 0) found = pressable;
    }
    if (found.length === 0) noMatch(selector, value);
    const [isUsable, wanted] = actionable[need];
    const [subject, verb] = found.length === 1 ? ['the element', "isn't"] : [`none of the ${found.length} elements`, 'is'];
    return found.find(isUsable) ?? fail(`${subject} matching ${describe(selector, value)} ${verb} ${wanted}`);
  };

  const middle = (box) => [box.x + box.width / 2, box.y + box.height / 2];
  // A point in this document's viewport, in the top page's, where the mouse moves. Inside a frame, that adds where the
  // frame's content starts...
  const onScreen = ([x, y]) => {
    for (let frame = window; frame.frameElement !== null; frame = frame.parent) {
      const element = frame.frameElement;
      const box = element.getBoundingClientRect();
      const style = frame.parent.getComputedStyle(element);
      x += box.x + element.clientLeft + parseFloat(style.paddingLeft);
      y += box.y + element.clientTop + parseFloat(style.paddingTop);
    }
    return [x, y].map(Math.floor);
  };
  // Whether a click at the point reaches the element, or something inside it: not clipped by a scrolled container,
  // not covered by a fixed bar, and inside the viewport...
  const reaches = (element, [x, y]) => {
    if (x < 0 || y < 0 || x >= innerWidth || y >= innerHeight) return false;
    // A frame may be out of the top page's view, where the mouse moves...
    if (window.frameElement !== null) {
      const [left, top] = onScreen([x, y]);
      if (left < 0 || top < 0 || left >= window.top.innerWidth || top >= window.top.innerHeight) return false;
    }
    const root = element.getRootNode();
    const top = (root.elementFromPoint ? root : document).elementFromPoint(x, y);
    return top !== null && (top === element || element.contains(top));
  };
  // The point a click reaches the element at: the center of its box, or, for an inline element that wraps, whose box's
  // center falls between its lines, the center of the first of its lines that a click reaches. Null when none does...
  const hitPoint = (element) => {
    const lines = [...element.getClientRects()].filter((box) => box.width > 0 && box.height > 0).map(middle);
    return [middle(element.getBoundingClientRect()), ...lines].find((point) => reaches(element, point)) ?? null;
  };
  // Scrolls the element to the center of every container that scrolls it, as a person would before clicking it. The
  // browser only scrolls the window, so it would click outside a container that clips the element, or on a fixed bar
  // that covers it. An element that a click already reaches stays where it is, so the page's scroll positions don't
  // change for nothing...
  const reveal = (element) => {
    if (hitPoint(element) === null) element.scrollIntoView({ block: 'center', inline: 'center', behavior: 'instant' });
  };
  // A label that a field assertion found by its text stands for the field it labels, as it does for `check`...
  const field = (selector, value = null) => {
    const element = first(selector, value);
    return element instanceof HTMLLabelElement && element.control !== null ? element.control : element;
  };
  const checkable = (selector) => {
    const element = field(selector);
    const isBox = element instanceof HTMLInputElement && ['checkbox', 'radio'].includes(element.type);
    return isBox ? element : fail(`${describe(selector)} isn't a checkbox or radio button`);
  };

  // Marks the element for a command that takes CSS, and returns the CSS that selects it. Without `keep`, earlier marks
  // go...
  const mark = (element, keep) => {
    if (!keep) document.querySelectorAll('[data-laravel-browser]').forEach((marked) => marked.removeAttribute('data-laravel-browser'));
    const id = String(++state.marks);
    element.setAttribute('data-laravel-browser', id);
    return `[data-laravel-browser="${id}"]`;
  };
  // The mark that `locate` leaves on an element isn't part of the page's source...
  const withoutMarks = (html) => html.replace(/ data-laravel-browser="\d+"/g, '');

  // In a URL pattern, `*` matches anything...
  const wildcard = (pattern, actual) =>
    new RegExp(`^${pattern.split('*').map((part) => part.replace(/[.*+?^${}()|[\]\\/]/g, '\\$&')).join('.*')}$`, 'u').test(actual);
  const url = () => new URL(location.href);
  const port = (url) => url.port || (url.protocol === 'https:' ? '443' : '80');
  const check = (passes, message) => (passes ? null : fail(message));

  const operations = {
    // Returns null, or the URL and start time of a navigation that hasn't finished, which may have become a download.
    // The flag is read after two timer turns, so a navigation that the page starts from a zero-delay timer has begun...
    settled: async () => {
      await new Promise((resolve) => setTimeout(() => setTimeout(resolve, 0), 0));
      check(document.readyState !== 'loading', 'the page is still loading');
      return state.navigating ? { url: state.destination, since: state.since } : null;
    },
    // The browser saved the navigation's response as a file, so the page stays...
    downloaded: () => {
      state.navigating = false;
      return null;
    },
    // Goes `delta` entries through the history, and returns the entry's key and the document's mark it leaves, for
    // `traversed`, or null when there's no entry to go to. The Navigation API lists only the entries of the page's own
    // origin. Those of another, such as a payment page, show only in `history.length`, which also counts the blank page
    // that each test's tab starts on...
    traverse: (delta) => {
      const canGo = delta < 0 ? navigation.canGoBack : navigation.canGoForward;
      if (!canGo && history.length - navigation.entries().length <= 1) return null;
      const key = canGo ? navigation.currentEntry.key : null;
      const left = (state.left = Math.random().toString(36).slice(2));
      // The traversal starts after this reply, which a page that leaves at once would otherwise lose...
      setTimeout(() => history.go(delta), 0);
      return [key, left];
    },
    // Passes once the page that `traverse` went to has loaded, in this document or another, where agent-browser's own
    // `back` sleeps a fixed 500 ms...
    traversed: (key, left) =>
      check(
        (state.left !== left || (key !== null && navigation.currentEntry?.key !== key)) && document.readyState !== 'loading',
        'the page is still going through its history',
      ),
    locate: (selector, value, need, press, keep) => {
      const element = usable(selector, value, need, press);
      if (need !== 'attached') reveal(element);
      return mark(element, keep);
    },
    // Marks the iframe that `within_frame` goes into, once its page has loaded. A test can only reach a page of its own
    // origin inside it...
    frame: (selector) => {
      const element = first(selector);
      if (!(element instanceof HTMLIFrameElement)) fail(`${describe(selector)} isn't an iframe`);
      const inside = element.contentDocument;
      if (inside === null) {
        fail(`the frame ${describe(selector)} shows a page of another origin, or is sandboxed, and a test can only reach inside a page of its own origin`);
      }
      // A frame shows a blank page before the one it loads...
      const source = element.getAttribute('src') ?? '';
      const blank = inside.URL === 'about:blank' && !['', 'about:blank'].includes(source) && !element.hasAttribute('srcdoc');
      check(inside.readyState === 'complete' && !blank, `the frame ${describe(selector)} is still loading`);
      return mark(element, true);
    },
    // Sets the field's value as typing would and returns true, or returns false when `agent-browser fill` should type it.
    // Typing nothing sends no events, so a framework such as React never sees an emptied field. The prototype's setter
    // goes around the one such a framework puts on the field, so the `input` event reports a change...
    setValue: (selector, value) => {
      const element = first(selector);
      const type = element instanceof HTMLInputElement ? HTMLInputElement : element instanceof HTMLTextAreaElement ? HTMLTextAreaElement : null;
      if (type === null || (value !== '' && !untypeable.includes(element.type))) return false;
      element.focus();
      Object.getOwnPropertyDescriptor(type.prototype, 'value').set.call(element, value);
      if (value !== '' && element.value === '') fail(`\`${value}\` isn't a valid value for an input of the type \`${element.type}\``);
      element.dispatchEvent(new Event('input', { bubbles: true }));
      element.dispatchEvent(new Event('change', { bubbles: true }));
      return true;
    },
    text: (selector) => first(selector).textContent ?? '',
    value: (selector) => inputValue(first(selector)),
    attribute: (selector, attribute) => first(selector).getAttribute(attribute),
    url: () => location.href,
    content: () =>
      withoutMarks((document.doctype ? new XMLSerializer().serializeToString(document.doctype) : '') + document.documentElement.outerHTML),
    caretToEnd: (selector) => {
      const element = first(selector);
      element.focus();
      try {
        element.setSelectionRange(element.value.length, element.value.length);
      } catch {}
      return null;
    },
    // Where the mouse should click the element, for a click that `agent-browser click` would aim at the center of its box
    // and miss. Null when the center reaches it. Inside a frame, the mouse always clicks, since `agent-browser click`
    // misses where the frame's content starts...
    aim: (selector) => {
      const element = first(selector);
      const box = element.getBoundingClientRect();
      const inFrame = window.frameElement !== null;
      if (!inFrame && reaches(element, middle(box))) return null;
      const point = hitPoint(element) ?? (inFrame ? middle(box) : null);
      return point === null ? null : onScreen(point);
    },
    // Where the mouse clicks the element, for a click that only the mouse can make, such as with the right button...
    center: (selector) => {
      const element = first(selector);
      reveal(element);
      return onScreen(hitPoint(element) ?? middle(element.getBoundingClientRect()));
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
      check(withoutMarks(first(selector).innerHTML).includes(code), `expected the source of ${describe(selector)} to contain \`${code}\`, but it doesn't`),
    sourceInMissing: (selector, code) =>
      check(!withoutMarks(first(selector).innerHTML).includes(code), `expected the source of ${describe(selector)} not to contain \`${code}\`, but it does`),
    seeLink: (link) => check(links(link).some(isVisible), `expected to see the link ${describe(link)}, but it isn't on the page or isn't visible`),
    dontSeeLink: (link) => check(links(link).length === 0, `expected not to see the link ${describe(link)}, but it's on the page`),
    checked: (selector) => check(checkable(selector).checked, `expected ${describe(selector)} to be checked, but it isn't`),
    notChecked: (selector) => check(!checkable(selector).checked, `expected ${describe(selector)} not to be checked, but it is`),
    indeterminate: (selector) => {
      const element = checkable(selector);
      return check(!element.checked && element.indeterminate, `expected ${describe(selector)} to be indeterminate, but it isn't`);
    },
    radioSelected: (field, value) =>
      check(first(field, value).checked === true, `expected the radio button ${describe(field, value)} to be selected, but it isn't`),
    radioNotSelected: (field) => {
      const radios = find(field);
      if (radios.length === 0) noMatch(field);
      return check(!radios.some((radio) => radio.checked === true), `expected no radio button in ${describe(field)} to be selected, but one is`);
    },
    selected: (selector, value) => {
      const actual = inputValue(field(selector));
      return check(actual === value, `expected \`${value}\` to be selected in ${describe(selector)}, but \`${actual}\` is`);
    },
    notSelected: (selector, value) =>
      check(inputValue(field(selector)) !== value, `expected \`${value}\` not to be selected in ${describe(selector)}, but it is`),
    hasValue: (selector, value) => {
      const actual = inputValue(field(selector));
      return check(actual === value, `expected ${describe(selector)} to have the value \`${value}\`, but it has \`${actual}\``);
    },
    valueIsNot: (selector, value) =>
      check(inputValue(field(selector)) !== value, `expected ${describe(selector)} not to have the value \`${value}\`, but it does`),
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
    enabled: (field) => check(!isDisabled(first(field)), `expected ${describe(field)} to be enabled, but it's disabled`),
    disabled: (field) => check(isDisabled(first(field)), `expected ${describe(field)} to be disabled, but it's enabled`),
    buttonEnabled: (button) =>
      check(!isDisabled(usable(button, null, 'attached', true)), `expected ${describe(button)} to be enabled, but it's disabled`),
    buttonDisabled: (button) =>
      check(isDisabled(usable(button, null, 'attached', true)), `expected ${describe(button)} to be disabled, but it's enabled`),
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

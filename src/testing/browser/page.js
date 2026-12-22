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
    // A command that is running when its tab closes never gets an answer, so the driver closes the tab instead...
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
  // The elements under a root, with the ones inside its open shadow roots...
  const descendants = (root) => [
    ...(root.shadowRoot ? descendants(root.shadowRoot) : []),
    ...[...root.querySelectorAll('*')].flatMap((element) => [element, ...(element.shadowRoot ? descendants(element.shadowRoot) : [])]),
  ];
  // An element with `visibility: hidden` can contain visible ones, so only its own text is hidden...
  const isRemoved = (element) => (getComputedStyle(element).display === 'contents' ? !isVisible(element) : !element.checkVisibility());
  const showsOwnText = (element) =>
    getComputedStyle(element).visibility === 'visible' && !(element instanceof HTMLDetailsElement && !element.open);
  const textOf = (element, cache, shown = false) => {
    if (cache.has(element)) return cache.get(element);
    let text = '';
    const ownText = !shown || showsOwnText(element);
    if (shown && isRemoved(element)) {
      text = '';
    } else if (element instanceof HTMLInputElement && ['button', 'submit', 'reset'].includes(element.type)) {
      text = ownText ? element.value : '';
    } else {
      for (const node of [...element.childNodes, ...(element.shadowRoot?.childNodes ?? [])]) {
        if (node.nodeType === Node.TEXT_NODE) text += ownText ? node.nodeValue : '';
        else if (node.nodeType === Node.ELEMENT_NODE && !isSkipped(node)) text += textOf(node, cache, shown);
      }
    }
    cache.set(element, text);
    return text;
  };

  const byText = (roots, needle, exact, shown = false) => {
    const wanted = normalize(needle);
    const matches = exact
      ? (text) => normalize(text) === wanted
      : (text) => normalize(text).toLowerCase().includes(wanted.toLowerCase());
    const cache = new Map();
    const found = new Set();
    for (const root of roots) {
      for (const element of [root, ...descendants(root)]) {
        if (element.closest(skipped) || !matches(textOf(element, cache, shown))) continue;
        const child = [...element.children, ...(element.shadowRoot?.children ?? [])].some((child) => !isSkipped(child) && matches(textOf(child, cache, shown)));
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
      const roots = descendants(document).flatMap((element) => element.shadowRoot ?? []);
      return [document, ...roots].flatMap((root) => [...root.querySelectorAll(css)]);
    } catch {
      return fail(`\`${css}\` isn't a valid CSS selector`);
    }
  };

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
  const hasBox = (element) => {
    const box = element.getBoundingClientRect();
    return box.width > 0 && box.height > 0 && element.checkVisibility({ visibilityProperty: true });
  };
  const hasShownText = (node) => {
    const range = document.createRange();
    range.selectNodeContents(node);
    const box = range.getBoundingClientRect();
    return box.width > 0 && box.height > 0 && getComputedStyle(node.parentElement ?? node.getRootNode().host).visibility === 'visible';
  };
  const contentsOf = (element) => {
    const assigned = element instanceof HTMLSlotElement ? element.assignedNodes() : [];
    return assigned.length > 0 ? assigned : [...(element.shadowRoot ?? element).childNodes];
  };
  // An element with `display: contents` has no box, so it's as visible as what it contains...
  const isVisible = (element) =>
    getComputedStyle(element).display === 'contents'
      ? contentsOf(element).some((node) =>
          node instanceof Element ? isVisible(node) : node instanceof Text && hasShownText(node),
        )
      : hasBox(element);
  const controls = 'a[href], button, input, select, textarea, option, optgroup, [contenteditable], [role]';
  const isDisabled = (element) => {
    // A control inherits `aria-disabled` from the closest element that sets it...
    const aria = element.matches(controls) ? element.closest('[aria-disabled=true], [aria-disabled=false]') : element;
    if (aria?.getAttribute('aria-disabled') === 'true') return true;
    if (!['BUTTON', 'INPUT', 'SELECT', 'TEXTAREA', 'OPTION', 'OPTGROUP'].includes(element.nodeName)) return false;
    if (element.disabled || (element.nodeName === 'OPTION' && element.closest('optgroup[disabled]') !== null)) return true;
    const fieldset = element.closest('fieldset[disabled]');
    return fieldset !== null && !fieldset.querySelector(':scope > legend')?.contains(element);
  };
  // A label stands for its field, but an element inside a label can have the focus itself...
  const isFocused = (element) => [element, controlOf(element)].some((target) => target.getRootNode().activeElement === target);
  const inputValue = (element) =>
    element instanceof HTMLInputElement || element instanceof HTMLTextAreaElement || element instanceof HTMLSelectElement
      ? element.value
      : fail(`the element isn't an input, select, or text area, so it has no value`);
  const selectedValues = (element) =>
    element instanceof HTMLSelectElement && element.multiple
      ? [...element.selectedOptions].map((option) => option.value)
      : [inputValue(element)];
  const buttons = 'button, input[type=submit], input[type=button], input[type=reset], [role=button], a[href]';
  const links = (link) => {
    if (isCss(link) || link.startsWith('@')) return find(link);
    const cache = new Map();
    return all('a, [role=link]').filter((element) => normalize(textOf(element, cache)) === normalize(link));
  };
  const untypeable = ['date', 'datetime-local', 'month', 'week', 'time', 'color', 'range'];
  // The browser empties, clamps, or replaces a value that an input can't hold, so try it on a copy...
  const canHold = (element, value) => {
    if (element.type === 'color') return CSS.supports('color', value);
    const copy = element.cloneNode();
    copy.value = value;
    return copy.value !== '' && (element.type !== 'range' || Number(copy.value) === Number(value));
  };

  const actionable = {
    attached: [() => true, 'attached'],
    visible: [hasBox, 'visible'],
    enabled: [(element) => hasBox(element) && !isDisabled(element), 'visible and enabled'],
    editable: [
      (element) => hasBox(element) && !isDisabled(element) && !element.readOnly,
      'visible, enabled, and editable',
    ],
  };

  const controlOf = (element) => (element.matches(controls) ? element : (element.closest('label')?.control ?? element));

  const usable = (selector, value, need, target) => {
    let found = find(selector, value);
    if (target === 'field') found = found.map(controlOf);
    if (target === 'button') {
      const pressable = found.map((element) => element.closest(buttons)).filter((element) => element !== null);
      if (pressable.length > 0) found = pressable;
    }
    if (found.length === 0) noMatch(selector, value);
    const [isUsable, wanted] = actionable[need];
    const [subject, verb] = found.length === 1 ? ['the element', "isn't"] : [`none of the ${found.length} elements`, 'is'];
    return found.find(isUsable) ?? fail(`${subject} matching ${describe(selector, value)} ${verb} ${wanted}`);
  };

  const middle = (box) => [box.x + box.width / 2, box.y + box.height / 2];
  // The mouse moves in the top page's viewport, so a point in a frame adds where the frame's content starts...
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
  const elementAt = (page, [x, y]) => {
    let hit = page.elementFromPoint(x, y);
    for (let inner = hit; inner?.shadowRoot; ) {
      inner = inner.shadowRoot.elementFromPoint(x, y);
      if (inner === null || inner === hit) break;
      hit = inner;
    }
    return hit;
  };
  const parentOf = (element) => element.assignedSlot ?? element.parentElement ?? element.getRootNode().host ?? null;
  // What a click at a point lands on: the page's element, or what covers its frame in the top page...
  const landsOn = (point) => {
    const frame = window.frameElement;
    if (frame !== null) {
      const above = elementAt(window.top.document, onScreen(point));
      if (above !== frame) return above;
    }
    return elementAt(document, point);
  };
  const reaches = (element, point) => {
    const [x, y] = point;
    if (x < 0 || y < 0 || x >= innerWidth || y >= innerHeight) return false;
    // A click anywhere on a button counts as one on the label or icon inside it...
    const target = element.matches(controls) ? element : (element.closest('a, button, label, [role=button]') ?? element);
    const hit = landsOn(point);
    for (let above = hit; above !== null; above = parentOf(above)) if (above === target) return true;
    return hit !== null && hit.closest('a, button, label')?.control === element;
  };
  // The center of a link that wraps can fall between its lines, so try the center of each line too...
  const hitPoint = (element) => {
    // A styled checkbox or radio button is often hidden, and its label takes the click...
    const labels = isBox(element) ? [...element.labels] : [];
    const lines = [element, ...labels].flatMap((target) => [...target.getClientRects()]).filter((box) => box.width > 0 && box.height > 0).map(middle);
    return [middle(element.getBoundingClientRect()), ...lines].find((point) => reaches(element, point)) ?? null;
  };
  // The browser only scrolls the window, so scroll the element's containers too, unless a click already reaches it...
  const reveal = (element) => {
    if (hitPoint(element) === null) element.scrollIntoView({ block: 'center', inline: 'center', behavior: 'instant' });
  };
  const tag = (element) => `\`<${element.localName}${element.id ? `#${element.id}` : ''}>\``;
  const field = (selector) => controlOf(first(selector));
  const checkedRoles = ['checkbox', 'radio', 'switch', 'menuitemcheckbox', 'menuitemradio'];
  const isBox = (element) => element instanceof HTMLInputElement && ['checkbox', 'radio'].includes(element.type);
  const isChecked = (element) =>
    isBox(element) ? element.checked : checkedRoles.includes(element.getAttribute('role')) && element.getAttribute('aria-checked') === 'true';
  const checkable = (selector) => {
    const element = field(selector);
    const isCheckable = isBox(element) || checkedRoles.includes(element.getAttribute('role'));
    return isCheckable ? element : fail(`${describe(selector)} isn't a checkbox or radio button`);
  };

  const mark = (element, keep) => {
    if (!keep) all('[data-laravel-browser]').forEach((marked) => marked.removeAttribute('data-laravel-browser'));
    const id = String(++state.marks);
    element.setAttribute('data-laravel-browser', id);
    return `[data-laravel-browser="${id}"]`;
  };
  const withoutMarks = (html) => html.replace(/ data-laravel-browser="\d+"/g, '');

  const check = (passes, message) => (passes ? null : fail(message));

  const operations = {
    // Wait two timer turns, so a navigation that the page starts from a zero-delay timer has begun...
    settled: async () => {
      await new Promise((resolve) => setTimeout(() => setTimeout(resolve, 0), 0));
      check(document.readyState !== 'loading', 'the page is still loading');
      return state.navigating ? { url: state.destination, since: state.since } : null;
    },
    downloaded: () => {
      state.navigating = false;
      return null;
    },
    // The Navigation API leaves out other origins' entries, which `history.length` counts with the blank start page...
    traverse: (delta) => {
      const canGo = delta < 0 ? navigation.canGoBack : navigation.canGoForward;
      if (!canGo && history.length - navigation.entries().length <= 1) return null;
      const key = canGo ? navigation.currentEntry.key : null;
      const left = (state.left = Math.random().toString(36).slice(2));
      // The traversal starts after this reply, which a page that leaves at once would otherwise lose...
      setTimeout(() => history.go(delta), 0);
      return [key, left];
    },
    traversed: (key, left) =>
      check(
        (state.left !== left || (key !== null && navigation.currentEntry?.key !== key)) && document.readyState !== 'loading',
        'the page is still going through its history',
      ),
    locate: (selector, value, need, target, keep) => {
      const element = usable(selector, value, need, target);
      if (need !== 'attached') reveal(element);
      return mark(element, keep);
    },
    frame: (selector) => {
      const element = first(selector);
      if (!(element instanceof HTMLIFrameElement)) fail(`${describe(selector)} isn't an iframe`);
      const inside = element.contentDocument;
      if (inside === null) {
        fail(`the frame ${describe(selector)} shows a page of another origin, or is sandboxed, and a test can only reach inside a page of its own origin`);
      }
      const source = element.getAttribute('src') ?? '';
      const blank = inside.URL === 'about:blank' && !['', 'about:blank'].includes(source) && !element.hasAttribute('srcdoc');
      check(inside.readyState === 'complete' && !blank, `the frame ${describe(selector)} is still loading`);
      return mark(element, true);
    },
    isInShadowRoot: (selector) => first(selector).getRootNode() !== document,
    // Typing nothing sends no events, `agent-browser` can't type in a shadow root, and React puts its own setter on the
    // field, so use the prototype's...
    setValue: (selector, value) => {
      const element = first(selector);
      const type = element instanceof HTMLInputElement ? HTMLInputElement : element instanceof HTMLTextAreaElement ? HTMLTextAreaElement : null;
      if (type === null) return false;
      if (value !== '' && ['number', ...untypeable].includes(element.type) && !canHold(element, value)) {
        fail(`\`${value}\` isn't a valid value for an input of the type \`${element.type}\``);
      }
      if (value !== '' && !untypeable.includes(element.type) && element.getRootNode() === document) return false;
      element.focus();
      Object.getOwnPropertyDescriptor(type.prototype, 'value').set.call(element, value);
      element.dispatchEvent(new Event('input', { bubbles: true }));
      element.dispatchEvent(new Event('change', { bubbles: true }));
      return true;
    },
    select: (selector, wanted) => {
      const element = first(selector);
      if (!(element instanceof HTMLSelectElement)) return false;
      const options = [...element.options];
      const chosen = wanted.map((value) => {
        const option = options.find((option) => option.value === value) ?? options.find((option) => normalize(option.label) === normalize(value));
        if (option === undefined) fail(`the select has no option with the value or label \`${value}\``);
        return isDisabled(option) ? fail(`the option \`${value}\` is disabled`) : option;
      });
      element.focus();
      element.selectedIndex = -1;
      for (const option of chosen) option.selected = true;
      element.dispatchEvent(new Event('input', { bubbles: true }));
      element.dispatchEvent(new Event('change', { bubbles: true }));
      return true;
    },
    isChecked: (selector) => isChecked(checkable(selector)),
    focus: (selector) => {
      field(selector).focus();
      return null;
    },
    text: (selector) => first(selector).textContent ?? '',
    value: (selector) => inputValue(field(selector)),
    attribute: (selector, attribute) => first(selector).getAttribute(attribute),
    url: () => location.href,
    title: () => document.title,
    content: () =>
      withoutMarks((document.doctype ? new XMLSerializer().serializeToString(document.doctype) : '') + document.documentElement.outerHTML),
    caretToEnd: (selector) => {
      first(selector).focus();
      // Email and number inputs refuse `setSelectionRange`...
      getSelection().modify('move', 'forward', 'documentboundary');
      return null;
    },
    // Null when `agent-browser click` hits the element. It misses inside a frame or a shadow root, and in the middle
    // of a wrapped link, so there the mouse clicks...
    aim: (selector, withMouse) => {
      const element = first(selector);
      reveal(element);
      const center = middle(element.getBoundingClientRect());
      const point = hitPoint(element);
      if (point === null) {
        const hit = landsOn(center);
        fail(`a click would miss the element, ${hit === null ? "since it's outside the window" : `and land on ${tag(hit)} instead`}`);
      }
      const isPlain = window.frameElement === null && element.getRootNode() === document && reaches(element, center);
      return isPlain && !withMouse ? null : onScreen(point);
    },

    see: (text) =>
      check(byText([document.documentElement], text, false, true).some(isVisible), `expected to see \`${text}\`, but it isn't on the page or isn't visible`),
    dontSee: (text) =>
      check(!byText([document.documentElement], text, false, true).some(isVisible), `expected not to see \`${text}\`, but it's on the page`),
    seeIn: (selector, text) => {
      const roots = find(selector);
      if (roots.length === 0) noMatch(selector);
      return check(byText(roots, text, false, true).some(isVisible), `expected to see \`${text}\` in ${describe(selector)}, but it isn't there or isn't visible`);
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
    checked: (selector) => check(isChecked(checkable(selector)), `expected ${describe(selector)} to be checked, but it isn't`),
    notChecked: (selector) => check(!isChecked(checkable(selector)), `expected ${describe(selector)} not to be checked, but it is`),
    indeterminate: (selector) => {
      const element = checkable(selector);
      const isIndeterminate = isBox(element) ? !element.checked && element.indeterminate : element.getAttribute('aria-checked') === 'mixed';
      return check(isIndeterminate, `expected ${describe(selector)} to be indeterminate, but it isn't`);
    },
    radioSelected: (field, value) =>
      check(isChecked(first(field, value)), `expected the radio button ${describe(field, value)} to be selected, but it isn't`),
    radioNotSelected: (field) => {
      const radios = find(field).map(controlOf);
      if (radios.length === 0) noMatch(field);
      return check(!radios.some(isChecked), `expected no radio button in ${describe(field)} to be selected, but one is`);
    },
    selected: (selector, value) => {
      const actual = selectedValues(field(selector));
      const found = actual.map((value) => `\`${value}\``).join(', ') || 'nothing';
      return check(actual.includes(value), `expected \`${value}\` to be selected in ${describe(selector)}, but ${found} ${actual.length > 1 ? 'are' : 'is'}`);
    },
    notSelected: (selector, value) =>
      check(!selectedValues(field(selector)).includes(value), `expected \`${value}\` not to be selected in ${describe(selector)}, but it is`),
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
    enabled: (selector) => check(!isDisabled(field(selector)), `expected ${describe(selector)} to be enabled, but it's disabled`),
    disabled: (selector) => check(isDisabled(field(selector)), `expected ${describe(selector)} to be disabled, but it's enabled`),
    buttonEnabled: (button) =>
      check(!isDisabled(usable(button, null, 'attached', 'button')), `expected ${describe(button)} to be enabled, but it's disabled`),
    buttonDisabled: (button) =>
      check(isDisabled(usable(button, null, 'attached', 'button')), `expected ${describe(button)} to be disabled, but it's enabled`),
    focused: (selector) => check(find(selector).some(isFocused), `expected ${describe(selector)} to be focused, but it isn't`),
    notFocused: (selector) => check(!find(selector).some(isFocused), `expected ${describe(selector)} not to be focused, but it is`),
  };

  try {
    return { ok: (await operations[name](...args)) ?? null };
  } catch (error) {
    if (error instanceof Failure) return { fail: error.message };
    return { fail: `the page failed to run \`${name}\`: ${error}` };
  }
}

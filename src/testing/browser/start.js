// Runs before the scripts of each document, and keeps the globals that `page.js` uses from the page's own...
window.__laravelBrowserGlobals ??= {
  AbortController, CSS, Date, Element, Error, Event, HTMLDetailsElement, HTMLIFrameElement, HTMLInputElement,
  HTMLLabelElement, HTMLSelectElement, HTMLSlotElement, HTMLTextAreaElement, Map, Math, Node, Number, Object, Promise,
  Reflect, Set, String, Text, XMLSerializer, addEventListener, getComputedStyle, getSelection, history, navigation,
  parseFloat, requestAnimationFrame, setTimeout,
};
// A frame can keep its window for the next document, so keep which document has run its `defer` and module scripts...
document.addEventListener('DOMContentLoaded', () => (window.__laravelBrowserReady = document), { once: true });
// Resolves once Inertia shows its first page or can't...
window.__laravelBrowserInertia ??= new Promise((resolve) => {
  // `history.state` can't tell, because the browser keeps it when it loads the same page again...
  document.addEventListener('inertia:navigate', resolve, { once: true });
  addEventListener('unhandledrejection', resolve, { once: true });
  addEventListener(
    'error',
    ({ target, filename }) => {
      // The browser hides the file of an error in another origin's script, such as a widget's...
      const failed = target === window ? filename !== '' : target instanceof HTMLScriptElement && target.type === 'module';
      if (failed) resolve();
    },
    true,
  );
});

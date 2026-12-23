// Runs before the scripts of each document, and resolves once Inertia shows its first page or can't...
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

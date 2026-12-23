// Sets <html data-theme> before first paint, so the wrong theme never flashes. It
// is a file because the content security policy forbids inline script. It repeats
// the rule of src/design/theme.ts, and a unit test holds the two together.
(function () {
  var choice = null;
  var dark = false;
  try {
    choice = window.localStorage.getItem("orrery.theme");
  } catch {
    // Storage can be blocked: nothing was chosen, which is paper.
  }
  try {
    dark = window.matchMedia("(prefers-color-scheme: dark)").matches;
  } catch {
    // No answer: paper.
  }
  var night = choice === "night" || (choice === "system" && dark);
  document.documentElement.dataset.theme = night ? "night" : "paper";
})();

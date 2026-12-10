/**
 * Runs in the page's <head> before it is drawn: marks a Mac visitor with <html data-os="mac">, and
 * an Intel Mac with data-chip="intel" too, so CSS (the on-mac and on-intel-mac variants in
 * globals.css) can show the Mac download first without sending the buttons to the browser as
 * JavaScript. iPhones say "like Mac OS X" but never "Macintosh"; iPads in desktop mode say
 * "Macintosh" too, and only they have a touch screen. Only Chromium browsers
 * say the chip; Safari and Firefox never do, so their Macs count as Apple silicon.
 */
export const MARK_VISITOR_PLATFORM_SCRIPT = `(function () {
  var ua = navigator.userAgent;
  if (!/Macintosh/.test(ua) || navigator.maxTouchPoints > 1) return;
  var root = document.documentElement;
  root.dataset.os = "mac";
  var uaData = navigator.userAgentData;
  if (!uaData || !uaData.getHighEntropyValues) return;
  uaData.getHighEntropyValues(["architecture"]).then(function (values) {
    if (values.architecture === "x86") root.dataset.chip = "intel";
  }, function () {});
})();`;

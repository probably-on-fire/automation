// FIRST, before the app's own code is even fetched: take the key out of the address bar.
// Aired's page opens /app/#key=<key> (contract 3.2). The app is some megabytes and takes
// seconds to start on a slow tablet, and might not start at all; the key must not sit in
// the address bar (and the tab's history entry) for that time. So this small script:
// 1. removes the #... part from the address and from this history entry, at once;
// 2. hands a well-formed key to the app through this tab's own sessionStorage, under
//    "aired.key.arriving". The app takes it from there when it starts, removes that entry,
//    and keeps the key where it keeps it for the session (lib/app.dart, takeArrivingKey).
// Nothing here is logged or shown. If the tab's storage is turned off the key is dropped
// and the app asks for it. Note: the browser's own list of visited addresses may have
// recorded the address with the key before any script ran; no page can remove that.
(function () {
  try {
    var hash = window.location.hash || "";
    if (hash.charAt(0) === "#") hash = hash.substring(1);
    var parts = hash.split("&");
    var key = null;
    var had = false;
    for (var i = 0; i < parts.length; i++) {
      if (parts[i].indexOf("key=") === 0) {
        had = true;
        if (key === null) key = parts[i].substring(4);
      }
    }
    if (!had) return;
    window.history.replaceState(
      window.history.state, "", window.location.pathname + window.location.search);
    if (/^[0-9a-fA-F]{64}$/.test(key)) {
      try {
        window.sessionStorage.setItem("aired.key.arriving", key);
      } catch (e) { /* storage is off: the app will ask for the key */ }
    }
  } catch (e) { /* nothing more can be done here; the app tries again when it starts */ }
})();

{{flutter_js}}
{{flutter_build_config}}

// The Aired app is served by Aired itself, on the station PC, and must work with no
// internet at all (the station's own network may have none). So:
// - no service worker is registered (Aired serves the files fresh each time);
// - the drawing code (CanvasKit) is the copy in this folder, never one from the internet
//   (the build is made with --no-web-resources-cdn);
// - letters the built-in font does not have are never looked for on the internet: the
//   folder named here holds no fonts, so such a letter is drawn as an empty box.
_flutter.loader.load({
  config: {
    canvasKitBaseUrl: "canvaskit/",
    fontFallbackBaseUrl: "fonts-not-bundled/",
  },
});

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

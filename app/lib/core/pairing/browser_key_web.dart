import 'dart:js_interop';
import 'dart:js_interop_unsafe';

import 'browser_key.dart';

/// The browser page, through the SDK's `dart:js_interop` (no package needed).
BrowserPage? thisPage() => _WebPage();

class _WebPage implements BrowserPage {
  JSObject? _object(JSObject on, String name) {
    final value = on[name];
    return value.isA<JSObject>() ? value as JSObject : null;
  }

  String _string(JSObject on, String name) {
    final value = on[name];
    return value.isA<JSString>() ? (value as JSString).toDart : '';
  }

  @override
  String get fragment {
    final location = _object(globalContext, 'location');
    if (location == null) return '';
    final hash = _string(location, 'hash');
    return hash.startsWith('#') ? hash.substring(1) : hash;
  }

  @override
  void dropFragment() {
    try {
      final location = _object(globalContext, 'location');
      final history = _object(globalContext, 'history');
      if (location == null || history == null) return;
      final address = '${_string(location, 'pathname')}${_string(location, 'search')}';
      // `callMethodVarArgs`, not `callMethod`: `callMethod` leaves out every argument from
      // the first null one on, so a null state made this `history.replaceState()` with no
      // arguments at all, which the browser refuses, and the key stayed in the address bar
      // (found by running the browser build in a real browser, track APP-A3).
      history.callMethodVarArgs<JSAny?>(
        'replaceState'.toJS,
        <JSAny?>[history['state'], ''.toJS, address.toJS],
      );
    } on Object {
      // Nothing more can be done; the key is still not shown by the app.
    }
  }

  @override
  String? readSession(String name) {
    try {
      final storage = _object(globalContext, 'sessionStorage');
      if (storage == null) return null;
      final value = storage.callMethod<JSAny?>('getItem'.toJS, name.toJS);
      return value.isA<JSString>() ? (value as JSString).toDart : null;
    } on Object {
      return null; // storage turned off: the key lasts for this page only
    }
  }

  @override
  void writeSession(String name, String value) {
    try {
      _object(globalContext, 'sessionStorage')
          ?.callMethod<JSAny?>('setItem'.toJS, name.toJS, value.toJS);
    } on Object {
      // Storage turned off: the key lasts for this page only.
    }
  }

  @override
  void removeSession(String name) {
    try {
      _object(globalContext, 'sessionStorage')?.callMethod<JSAny?>('removeItem'.toJS, name.toJS);
    } on Object {
      // Storage turned off: there is nothing kept to remove.
    }
  }
}

// The browser build's key (contract 3.2; review I9): taken from `/app/#key=`, kept for the
// browser session, and removed from the address bar and history at once.

import 'package:aired_app/core/pairing/browser_key.dart';
import 'package:flutter_test/flutter_test.dart';

class FakePage implements BrowserPage {
  FakePage(this.fragment);

  @override
  String fragment;

  final Map<String, String> session = {};
  int dropped = 0;

  @override
  void dropFragment() {
    dropped++;
    fragment = '';
  }

  @override
  String? readSession(String name) => session[name];

  @override
  void writeSession(String name, String value) => session[name] = value;

  @override
  void removeSession(String name) => session.remove(name);
}

final String key = 'a1' * 32;

void main() {
  test('the key is taken, kept for the session, and removed from the address', () {
    final page = FakePage('key=$key');
    expect(takeBrowserKey(page), key);
    expect(page.dropped, 1);
    expect(page.fragment, isEmpty);
    expect(page.session[browserKeySessionName], key);
  });

  test('a reload (no #key= any more) uses the key kept for the session', () {
    final page = FakePage('key=$key');
    takeBrowserKey(page);
    expect(takeBrowserKey(page), key);
    expect(page.dropped, 1, reason: 'nothing to remove the second time');
  });

  test('a bad key is still removed from the address, and not kept', () {
    final page = FakePage('key=not-a-key');
    expect(takeBrowserKey(page), isNull);
    expect(page.dropped, 1);
    expect(page.session, isEmpty);
  });

  test('no key anywhere: none', () {
    final page = FakePage('');
    expect(takeBrowserKey(page), isNull);
    expect(page.dropped, 0);
  });

  test('outside a browser: none, and nothing breaks', () {
    expect(takeBrowserKey(), isNull);
  });
}

import 'package:http/http.dart' as http;

import 'http_client_io.dart' if (dart.library.js_interop) 'http_client_web.dart' as platform;

/// How long making a connection may take. Shorter than a command's 10 s deadline, so a
/// request can never connect, and so reach Aired, after the app has given up on it
/// (review C1): by the deadline it has either been written or never will be.
const Duration connectTimeout = Duration(seconds: 5);

/// The platform's HTTP client, with [connectTimeout] on installed apps (the browser's own
/// `fetch` is cancelled by the request's abort trigger, connecting included).
http.Client createAiredHttpClient() => platform.createClient(connectTimeout);

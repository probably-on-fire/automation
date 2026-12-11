import 'package:http/browser_client.dart';
import 'package:http/http.dart' as http;

/// `fetch` with an `AbortController`: the deadline's abort cancels it at any stage.
http.Client createClient(Duration connectTimeout) => BrowserClient();

// Route ONLY Twitch's 2K playlist/token check (~2 KB) through local wireproxy.
// Video CDN segments (*.hls.ttvnw.net), chat, browsing, and games go DIRECT.
// If wireproxy is not running, fails over immediately to DIRECT.
function FindProxyForURL(url, host) {
  if (host === "usher.ttvnw.net" || host === "gql.twitch.tv") {
    return "SOCKS5 127.0.0.1:1080; DIRECT";
  }
  return "DIRECT";
}

// workspace-web serves the two browser applications on the workspace's existing HTTP port.
package main

import (
	"log"
	"net/http"
	"net/http/httputil"
	"net/url"
	"strings"
	"time"
)

func main() {
	server := &http.Server{
		Addr:              ":8080",
		Handler:           workspaceWeb(loopbackProxy("8082", true), loopbackProxy("8787", false)),
		ReadHeaderTimeout: 10 * time.Second,
		IdleTimeout:       60 * time.Second,
	}
	log.Fatal(server.ListenAndServe())
}

func loopbackProxy(port string, keepIdentity bool) *httputil.ReverseProxy {
	return loopbackProxyTo("127.0.0.1:"+port, keepIdentity)
}

// loopbackProxyTo is loopbackProxy with an injectable target host, so tests
// can point both halves at test servers.
func loopbackProxyTo(target string, keepIdentity bool) *httputil.ReverseProxy {
	return &httputil.ReverseProxy{
		Rewrite: func(r *httputil.ProxyRequest) {
			r.Out.URL.Scheme = "http"
			r.Out.URL.Host = target
			// Both apps need the browser's Host. VSCodium also consults proxy headers
			// when building its remote authority, so use Host as the sole source.
			r.Out.Host = r.In.Host
			r.Out.Header.Del("X-Original-Host")
			r.Out.Header.Del("X-Forwarded-Port")
			// The gateway's identity note is for quarkd only: the editor (and anything else on this port)
			// must never see it. Quark's proxy keeps it; quarkd removes it before the API sees it.
			if !keepIdentity {
				stripIdentityHeader(r.Out.Header)
			}
		},
	}
}

// stripIdentityHeader deletes the gateway identity note from a proxied request, in every spelling.
func stripIdentityHeader(h http.Header) {
	for k := range h {
		if strings.EqualFold(k, "X-Quark-Gateway-Identity") ||
			strings.HasPrefix(strings.ToLower(k), "x-quark-gateway-") ||
			strings.HasPrefix(strings.ToLower(k), "x-gateway-identity") ||
			strings.EqualFold(k, "X-Forwarded-Identity") {
			delete(h, k)
		}
	}
}

func workspaceWeb(quark, editor http.Handler) http.Handler {
	return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Path != "/code" && !strings.HasPrefix(r.URL.Path, "/code/") {
			quark.ServeHTTP(w, r)
			return
		}
		if !allowsEditorOrigin(r) {
			http.Error(w, "Editor requests must come from the workspace origin.", http.StatusForbidden)
			return
		}
		editor.ServeHTTP(w, r)
	})
}

// The editor can change files and run terminals using the workspace's SSO session.
// Browser WebSockets must carry the workspace origin. Ordinary same-origin GETs
// and navigations may omit Origin.
func allowsEditorOrigin(r *http.Request) bool {
	origins := r.Header.Values("Origin")
	if len(origins) == 0 {
		isRead := r.Method == http.MethodGet || r.Method == http.MethodHead
		return isRead && r.Header.Get("Upgrade") == ""
	}
	if len(origins) != 1 {
		return false
	}
	origin, err := url.Parse(origins[0])
	if err != nil || origin.User != nil || origin.Host == "" || origin.Path != "" ||
		origin.RawQuery != "" || origin.ForceQuery || origin.Fragment != "" {
		return false
	}
	switch origin.Scheme {
	case "http", "https":
		return strings.EqualFold(origin.Host, r.Host)
	default:
		return false
	}
}

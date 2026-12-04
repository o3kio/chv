#!/usr/bin/env node
// Loopback reverse proxy for the screenshot harness.
//
// The control plane serves the built SvelteKit UI on its HTTP listener. That
// listener also emits a Content-Security-Policy header that blocks the inline
// bootstrap script in the static build when the UI is served directly. A
// production install fronts the UI with nginx, which supplies the same
// WebSocket route the console needs. This proxy mirrors that edge:
//
//   * HTTP requests go to the control plane, with the CSP header removed.
//   * /ws/vms/{node_id}/{vm_id}/console goes to the agent, matching the nginx
//     location in the install template.
//
// It listens on loopback only and is not a production component.

import http from 'node:http';

const api = { host: '127.0.0.1', port: Number(process.env.API_PORT || 18080) };
const agent = {
  host: process.env.AGENT_HOST || '127.0.0.1',
  port: Number(process.env.AGENT_PORT || 8444)
};
const port = Number(process.env.PROXY_PORT || 18081);

function hostHeader(target) {
  const host = target.host.includes(':') ? `[${target.host}]` : target.host;
  return `${host}:${target.port}`;
}

function stripCsp(headers) {
  const out = { ...headers };
  delete out['content-security-policy'];
  delete out['content-security-policy-report-only'];
  return out;
}

const server = http.createServer((req, res) => {
  const headers = { ...req.headers, host: hostHeader(api) };
  const upstream = http.request({ ...api, path: req.url, method: req.method, headers });
  upstream.on('error', (err) => {
    if (!res.headersSent) {
      res.writeHead(502, { 'content-type': 'text/plain; charset=utf-8' });
      res.end(String(err));
    } else {
      res.destroy(err);
    }
  });
  upstream.on('response', (up) => {
    res.writeHead(up.statusCode || 502, stripCsp(up.headers));
    up.on('error', () => res.destroy());
    up.pipe(res);
  });
  req.on('error', () => upstream.destroy());
  req.pipe(upstream);
});

server.on('upgrade', (req, socket, head) => {
  const match = req.url.match(/^\/ws\/vms\/[^/]+\/(.*)$/);
  const target = match ? agent : api;
  const path = match ? `/vms/${match[1]}` : req.url;
  const headers = { ...req.headers, host: hostHeader(target) };
  const upstream = http.request({ ...target, path, method: req.method, headers });
  upstream.on('upgrade', (up, upSocket, upHead) => {
    socket.write(
      `HTTP/1.1 101 Switching Protocols\r\n` +
        Object.entries(up.headers)
          .map(([key, value]) => `${key}: ${value}`)
          .join('\r\n') +
        '\r\n\r\n'
    );
    if (upHead?.length) socket.write(upHead);
    upSocket.on('error', () => socket.destroy());
    socket.on('error', () => upSocket.destroy());
    upSocket.pipe(socket).pipe(upSocket);
  });
  upstream.on('response', (up) => {
    // A non-101 response to an upgrade request is a normal HTTP response.
    // Relay it instead of leaving the client socket hanging.
    const lines = [`HTTP/1.1 ${up.statusCode || 502} ${up.statusMessage || ''}`];
    for (const [key, value] of Object.entries(stripCsp(up.headers))) {
      if (Array.isArray(value)) {
        for (const item of value) lines.push(`${key}: ${item}`);
      } else if (value !== undefined) {
        lines.push(`${key}: ${value}`);
      }
    }
    socket.write(`${lines.join('\r\n')}\r\n\r\n`);
    up.on('error', () => socket.destroy());
    up.pipe(socket);
  });
  upstream.on('error', () => socket.destroy());
  socket.on('error', () => upstream.destroy());
  if (head?.length) upstream.write(head);
  upstream.end();
});

server.listen(port, '127.0.0.1', () => {
  console.log(`screenshot proxy ${port} -> api ${api.port}, agent ${agent.port}`);
});

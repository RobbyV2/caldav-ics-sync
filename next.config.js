// STATIC_EXPORT=true builds a static export (`out/`) for the single-binary build, where the Rust
// server embeds the UI (`just src build-single`). Otherwise Next.js runs as a standalone server
// behind the Rust proxy.
const isStaticExport = process.env.STATIC_EXPORT === 'true'
const appMode = process.env.APP_MODE || 'full'

/** @type {import('next').NextConfig} */
const nextConfig = {
  output: isStaticExport ? 'export' : 'standalone',
  trailingSlash: isStaticExport,
  // The Rust server proxies to the dev server, so requests arrive with its origin.
  allowedDevOrigins: ['127.0.0.1', 'localhost'],
  images: {
    unoptimized: isStaticExport,
  },
}

// In api-only mode Next.js is the entry point and forwards `/api` and `/ics` to the Rust server.
// `rewrites()` is incompatible with `output: 'export'`, so a static export never gets them.
if (!isStaticExport && appMode === 'api-only') {
  const serverPort = process.env.SERVER_PORT || '6765'
  // A wildcard bind address is not a destination; reach a server bound to it over loopback.
  const bindHost = process.env.SERVER_HOST || '127.0.0.1'
  const serverHost = ['0.0.0.0', '::', '[::]'].includes(bindHost) ? '127.0.0.1' : bindHost
  const apiUrl = process.env.NEXT_PUBLIC_API_URL || `http://${serverHost}:${serverPort}`
  nextConfig.rewrites = async () => ({
    beforeFiles: [],
    afterFiles: [],
    fallback: [
      { source: '/api/:path*', destination: `${apiUrl}/api/:path*` },
      { source: '/ics/:path*', destination: `${apiUrl}/ics/:path*` },
    ],
  })
}

export default nextConfig

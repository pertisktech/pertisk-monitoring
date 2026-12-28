# Spanline — AI Ops & LLM Observability Dashboard

An admin dashboard template for teams running AI features in production: token usage, provider
spend, request traces, model health, API keys, fallback routing, guardrails, billing and team
management — plus a landing page and authentication screens.

Built with React 19, TanStack Start, TypeScript and Tailwind CSS 4.

## Quick start

```sh
npm install
npm run dev
```

Then open http://localhost:8080.

## Scripts

| Command             | Description                                          |
| ------------------- | ---------------------------------------------------- |
| `npm run dev`       | Development server on port 8080                      |
| `npm run build`     | Production build (SSR + pre-rendered static pages)   |
| `npm start`         | Run the production build with Node.js                |
| `npm run typecheck` | TypeScript check                                     |
| `npm run lint`      | ESLint + Prettier check                              |
| `npm test`          | Vitest test suite                                    |

## Customising

- **Name, tagline, demo user:** `src/config/site.ts`
- **Colours and fonts:** tokens at the top of `src/styles.css`
- **Logo:** `src/components/brand/logo.tsx` and the icons in `public/`
- **Demo data:** `src/lib/*.ts`

Full documentation is in [`documentation/index.html`](documentation/index.html) — open it in any
browser.

All data in this template is sample data held in the browser. It never calls an AI provider and
never issues real API keys.

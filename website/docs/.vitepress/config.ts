import { defineConfig } from 'vitepress';

const agents = [
  {
    text: 'AI Agents',
    items: [
      { text: 'Overview & Parity', link: '/agents/overview' },
      { text: 'Native Agent CLI', link: '/agents/cli' },
      { text: 'MCP Server (pyro mcp)', link: '/agents/mcp' },
      { text: 'Tool-Calling SDK', link: '/agents/sdk' },
      { text: 'Security & Stored Identities', link: '/agents/security' },
    ],
  },
  {
    text: 'Related',
    items: [
      { text: 'Writing E2E tests with agents', link: '/e2e/ai-agents' },
      { text: 'PDF capture from CLI & MCP', link: '/pdf/cli' },
    ],
  },
];

const guide = [
  {
    text: 'Getting started',
    items: [
      { text: 'What is Pyro?', link: '/guide/introduction' },
      { text: 'How Pyro compares', link: '/guide/comparisons' },
      { text: 'Installation', link: '/guide/installation' },
      { text: 'Quick start', link: '/guide/quick-start' },
      { text: 'Choosing an API', link: '/guide/choosing-an-api' },
    ],
  },
  {
    text: 'Concepts',
    items: [
      { text: 'How it works', link: '/guide/how-it-works' },
      { text: 'Settling and auto-waiting', link: '/guide/settling' },
      { text: 'Profiles and pre-booted pages', link: '/guide/profiles' },
      { text: 'Connections and fork mode', link: '/guide/fork-mode' },
      { text: 'Rendering: screenshots and PDF', link: '/guide/rendering' },
    ],
  },
  {
    text: 'More',
    items: [
      { text: 'Platforms and limits', link: '/guide/platforms' },
      { text: 'Performance', link: '/guide/performance' },
      { text: 'Troubleshooting', link: '/guide/troubleshooting' },
      { text: 'FAQ', link: '/guide/faq' },
    ],
  },
];

const playwright = [
  {
    text: 'Coming from Playwright',
    items: [
      { text: 'Overview', link: '/playwright/overview' },
      { text: 'Migrating a suite', link: '/playwright/migration' },
      { text: 'Config and the test runner', link: '/playwright/runner' },
      { text: 'Fixtures, hooks and steps', link: '/playwright/fixtures' },
      { text: 'Assertions (expect)', link: '/playwright/assertions' },
      { text: 'Locators and selectors', link: '/playwright/locators' },
      { text: 'Network, routes and HAR', link: '/playwright/network' },
      { text: 'Screenshots and snapshots', link: '/playwright/snapshots' },
      { text: 'Clock, coverage, ARIA', link: '/playwright/advanced' },
      { text: 'Booting pages ahead', link: '/playwright/boot-pools' },
      { text: 'Behaviour differences', link: '/playwright/differences' },
      { text: 'API coverage', link: '/playwright/api-coverage' },
    ],
  },
];

const e2e = [
  {
    text: 'Fastest E2E tests',
    items: [
      { text: 'Why a native driver', link: '/e2e/overview' },
      { text: 'Your first test', link: '/e2e/first-test' },
      { text: 'Locators', link: '/e2e/locators' },
      { text: 'Steps and checks', link: '/e2e/steps' },
      { text: 'Requests and mocks', link: '/e2e/network' },
      { text: 'Profiles and page pools', link: '/e2e/profiles' },
      { text: 'Fork mode in tests', link: '/e2e/fork' },
      { text: 'Suite runner: pyro e2e', link: '/e2e/runner' },
      { text: 'One server, many workers', link: '/e2e/shared-server' },
      { text: 'Serving a build: --static', link: '/e2e/static' },
      { text: 'Visual tests', link: '/e2e/screenshots' },
      { text: 'Porting from Playwright', link: '/e2e/porting' },
      { text: 'Debugging failures', link: '/e2e/debugging' },
      { text: 'CI recipes', link: '/e2e/ci' },
      { text: 'Writing tests with AI agents', link: '/e2e/ai-agents' },
    ],
  },
];

const pdf = [
  {
    text: 'HTML & CSS to PDF',
    items: [
      { text: 'Overview', link: '/pdf/overview' },
      { text: 'CLI & agent capture', link: '/pdf/cli' },
      { text: 'SDK & print options', link: '/pdf/sdk' },
      { text: 'Batch & production scale', link: '/pdf/batch' },
    ],
  },
  {
    text: 'Related',
    items: [
      { text: 'Rendering: screenshots & fonts', link: '/guide/rendering' },
      { text: 'Recipe: batch of URLs to PDF', link: '/recipes/scraping-pdf-batch' },
      { text: 'Compare PDF engines', link: '/guide/comparisons#pdf-generation-pyro-vs-chrome-vs-pdfkit-vs-react-pdf' },
    ],
  },
];

const video = [
  {
    text: 'Walkthrough Videos',
    items: [
      { text: 'Overview', link: '/video/overview' },
      { text: 'Script format & SDK', link: '/video/script' },
      { text: 'TTS & caching', link: '/video/tts' },
      { text: 'Feature-Video Skill', link: '/video/skill' },
    ],
  },
  {
    text: 'Related',
    items: [
      { text: 'Native Agent CLI', link: '/agents/cli' },
      { text: 'Stored identities (pyro profile)', link: '/agents/security' },
      { text: 'CLI reference', link: '/reference/cli#video' },
    ],
  },
];

const audit = [
  {
    text: 'Site & App Audit',
    items: [
      { text: 'Overview', link: '/audit/overview' },
      { text: 'CLI (pyro audit)', link: '/audit/cli' },
      { text: 'SDK (@povio/pyro/audit)', link: '/audit/sdk' },
    ],
  },
  {
    text: 'Related',
    items: [
      { text: 'Visual tests & screenshots', link: '/e2e/screenshots' },
      { text: 'Rendering: screenshots & PDF', link: '/guide/rendering' },
      { text: 'CLI reference', link: '/reference/cli' },
    ],
  },
];

const scraping = [
  {
    text: 'Scraping and automation',
    items: [
      { text: 'Overview', link: '/scraping/overview' },
      { text: 'One-off fetches (CLI)', link: '/scraping/fetch' },
      { text: 'Scripting a browser', link: '/scraping/library' },
      { text: 'Stored profiles', link: '/scraping/profiles' },
      { text: 'Profiles booted once (fork)', link: '/scraping/fork-profiles' },
      { text: 'Proxies, user agents, headers', link: '/scraping/identity' },
      { text: 'Extracting data', link: '/scraping/extracting' },
      { text: 'Concurrency at scale', link: '/scraping/concurrency' },
      { text: 'Screenshots and PDFs', link: '/scraping/pdf' },
      { text: 'Puppeteer and raw CDP', link: '/scraping/cdp' },
      { text: 'Running as a service', link: '/scraping/service' },
    ],
  },
];

const pwRecipes = {
  text: 'Recipes',
  items: [
    { text: 'Sign in once (setup project)', link: '/recipes/playwright-setup-project-auth' },
    { text: 'Sharding in CI', link: '/recipes/playwright-ci-without-sharding' },
    { text: 'Chromium and Pyro side by side', link: '/recipes/playwright-side-by-side' },
    { text: 'Triage the first red run', link: '/recipes/playwright-triage-first-failures' },
  ],
};
const e2eRecipes = {
  text: 'Recipes',
  items: [
    { text: 'Project layout', link: '/recipes/e2e-project-layout' },
    { text: 'Signing in once', link: '/recipes/e2e-login-once' },
    { text: 'API seeding and cleanup', link: '/recipes/e2e-api-seeding-and-cleanup' },
    { text: 'Mocking backend states', link: '/recipes/e2e-mock-backend-states' },
    { text: 'Visual regression in CI', link: '/recipes/e2e-visual-regression-ci' },
  ],
};
const scrapingRecipes = {
  text: 'Recipes',
  items: [
    { text: 'A pool of signed-in identities', link: '/recipes/scraping-identity-pool' },
    { text: 'Fork-mode signed-in jobs', link: '/recipes/scraping-fork-signed-in-jobs' },
    { text: 'Data from single-page apps', link: '/recipes/scraping-spa-data' },
    { text: 'A batch of URLs to PDF', link: '/recipes/scraping-pdf-batch' },
    { text: 'Moving profiles securely', link: '/recipes/scraping-move-profiles-securely' },
  ],
};
const recipes = [
  { text: 'Recipes', items: [{ text: 'All recipes', link: '/recipes/overview' }] },
  { ...pwRecipes, text: 'From Playwright' },
  { ...e2eRecipes, text: 'Fast E2E' },
  { ...scrapingRecipes, text: 'Scraping' },
];

const reference = [
  {
    text: 'Reference',
    items: [
      { text: 'CLI', link: '/reference/cli' },
      { text: 'serve options', link: '/reference/serve' },
      { text: 'Environment variables', link: '/reference/env' },
      { text: 'SDK: Pyro class and Page', link: '/reference/sdk' },
      { text: 'SDK: locators and steps', link: '/reference/steps' },
      { text: 'Pyro.run wire format', link: '/reference/pyro-run' },
      { text: 'Pyro CDP domain', link: '/reference/cdp-domain' },
      { text: 'CDP coverage', link: '/reference/cdp' },
      { text: 'Web platform support', link: '/reference/web-platform' },
      { text: 'Changelog and versions', link: '/reference/versions' },
    ],
  },
];

export default defineConfig({
  title: 'Pyro',
  description:
    'A Rust headless browser on JavaScriptCore for fast E2E tests, Playwright suites, AI agents, scraping and HTML-to-PDF.',
  lang: 'en-US',
  cleanUrls: false,
  lastUpdated: false,
  outDir: '../dist',
  head: [
    ['link', { rel: 'icon', type: 'image/svg+xml', href: '/logo.svg' }],
    ['meta', { name: 'theme-color', content: '#dc1f26' }],
  ],
  markdown: { lineNumbers: false },
  themeConfig: {
    logo: '/logo.svg',
    nav: [
      { text: 'Agents', link: '/agents/overview', activeMatch: '^/agents/' },
      {
        text: 'E2E',
        activeMatch: '^/(playwright|e2e|recipes)/',
        items: [
          { text: 'Playwright drop-in', link: '/playwright/overview' },
          { text: 'Native E2E driver', link: '/e2e/overview' },
          { text: 'Recipes', link: '/recipes/overview' },
        ],
      },
      { text: 'PDF', link: '/pdf/overview', activeMatch: '^/pdf/' },
      { text: 'Video', link: '/video/overview', activeMatch: '^/video/' },
      { text: 'Audit', link: '/audit/overview', activeMatch: '^/audit/' },
      { text: 'Scraping', link: '/scraping/overview', activeMatch: '^/scraping/' },
      {
        text: 'Docs',
        activeMatch: '^/(guide|reference|status|benchmarks)/',
        items: [
          { text: 'Guide', link: '/guide/introduction' },
          { text: 'Compare', link: '/guide/comparisons' },
          { text: 'Benchmarks', link: '/benchmarks/overview' },
          { text: 'Reference', link: '/reference/cli' },
          { text: 'WPT Status', link: '/status/wpt.html' },
        ],
      },
    ],
    sidebar: {
      '/agents/': agents,
      '/playwright/': [...playwright, pwRecipes, ...e2e],
      '/e2e/': [...e2e, e2eRecipes, ...playwright],
      '/pdf/': pdf,
      '/video/': video,
      '/audit/': audit,
      '/scraping/': [...scraping, scrapingRecipes],
      '/recipes/': recipes,
      '/guide/': [...guide, ...reference],
      '/reference/': [...reference, ...guide],
    },
    search: { provider: 'local' },
    outline: { level: [2, 3] },
    socialLinks: [
      { icon: 'github', link: 'https://github.com/povio/pyro' },
      { icon: 'npm', link: 'https://www.npmjs.com/package/@povio/pyro' },
      {
        icon: {
          svg: '<svg viewBox="-4 2 29 32" fill="currentColor" aria-label="Povio"><path d="M10.1738 5.44751C15.2203 5.44751 19.3309 9.75897 19.3477 15.0227C19.3475 20.3532 15.237 24.6809 10.1738 24.6809C7.46687 24.6642 4.94347 23.428 3.27246 21.3059V32.0002H1V15.0393C1 9.7589 5.11067 5.44757 10.1738 5.44751ZM10.1738 7.76977C6.36394 7.76984 3.27246 11.0289 3.27246 15.0393C3.27257 19.0998 6.36401 22.4084 10.1738 22.4084C13.967 22.4084 17.0584 19.0998 17.0752 15.0393C17.0752 11.0288 13.9838 7.76977 10.1738 7.76977Z"/></svg>',
        },
        link: 'https://povio.com',
        ariaLabel: 'Povio',
      },
    ],
    footer: {
      message: 'AGPL-3.0-only. A derivative of Lightpanda. Built by Povio.',
      copyright: '© 2026 Povio',
    },
  },
});

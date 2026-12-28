#!/usr/bin/env node
// Run the dashboard browser matrix with Playwright.
const fs = require("fs");
const path = require("path");
const { createRequire } = require("module");
const { execFileSync } = require("child_process");

function loadPlaywright() {
  try {
    return require("playwright");
  } catch {
    const globalRoot = execFileSync("npm", ["root", "-g"], { encoding: "utf8", stdio: ["ignore", "pipe", "ignore"] }).trim();
    return createRequire(path.join(globalRoot, "index.js"))("playwright");
  }
}

const playwright = loadPlaywright();
const base = (process.env.PERTISK_BROWSER_URL || "https://localhost:18443").replace(/\/$/, "");
const credentialsFile = process.env.PERTISK_BROWSER_CREDENTIALS ||
  path.resolve(__dirname, "../.data/kind/test-admin.json");
const output = path.resolve(process.env.PERTISK_BROWSER_OUTPUT || path.resolve(__dirname, "../.data/browser"));
const engines = (process.env.PERTISK_BROWSER_ENGINES || "chromium").split(",");
const searchText = process.env.PERTISK_BROWSER_SEARCH || "Sample HTTP request";
const routes = ["/", "/nodes", "/workloads", "/hardware", "/performance", "/logs", "/events", "/dashboards", "/alerts", "/settings"];
const viewports = {
  desktop: { width: 1440, height: 900 },
  mobile: { width: 390, height: 844 },
};

async function settle(page) {
  await page.locator("h1").first().waitFor({ state: "visible", timeout: 15000 });
  await page.waitForLoadState("networkidle", { timeout: 5000 }).catch(() => {});
  await page.waitForTimeout(300);
}

async function main() {
  const credentials = JSON.parse(fs.readFileSync(credentialsFile, "utf8"));
  fs.mkdirSync(output, { recursive: true });
  const results = [];
  let failures = 0;

  for (const engine of engines) {
    const browser = await playwright[engine].launch();
    try {
      for (const [viewportName, viewport] of Object.entries(viewports)) {
        for (const theme of ["dark", "light"]) {
          const context = await browser.newContext({
            viewport,
            ignoreHTTPSErrors: process.env.PERTISK_BROWSER_IGNORE_HTTPS_ERRORS === "1",
            isMobile: engine !== "firefox" && viewportName === "mobile",
            hasTouch: viewportName === "mobile",
          });
          await context.addInitScript((value) => {
            if (!sessionStorage.getItem("browser-test-initialized")) {
              localStorage.setItem("pertisk-monitoring-appearance", value);
              sessionStorage.setItem("browser-test-initialized", "1");
            }
          }, theme);
          const page = await context.newPage();
          let errors = [];
          page.on("pageerror", (error) => errors.push(`JavaScript: ${error.message}`));
          page.on("response", (response) => {
            const url = new URL(response.url());
            if (url.pathname.startsWith("/api/") && response.status() >= 400) {
              if (url.pathname === "/api/v1/auth/me" && response.status() === 401) return;
              errors.push(`${response.status()} ${response.request().method()} ${url.pathname}`);
            }
          });

          const label = `${engine}-${viewportName}-${theme}`;
          try {
            await page.goto(base + "/");
            await page.locator('input[name="username"]').fill(credentials.username);
            await page.locator('input[name="password"]').fill(credentials.password);
            await page.locator('form.auth-form button').click();
            await page.locator("form.auth-form").waitFor({ state: "hidden", timeout: 15000 });

            for (const route of routes) {
              errors = [];
              try {
                await page.goto(base + route);
                await settle(page);
                if (route === "/logs") {
                  const input = page.getByRole("textbox", { name: "Search logs" });
                  await input.fill(searchText);
                  await Promise.all([
                    page.waitForResponse((r) => new URL(r.url()).pathname === "/api/v1/logs/search"),
                    page.getByRole("button", { name: "Search", exact: true }).click(),
                  ]);
                  await settle(page);
                  const matches = page.getByText(searchText).filter({ visible: true });
                  if ((await matches.count()) === 0) errors.push("Log search returned no sample messages");

                  await input.fill("pertisk-no-matching-log-9f83a7");
                  await page.getByRole("button", { name: "Search", exact: true }).click();
                  await page.getByText("No logs match these filters.").waitFor({ timeout: 10000 });

                  await input.fill(searchText);
                  await page.getByRole("button", { name: "Search", exact: true }).click();
                  await page.getByText(searchText).first().waitFor({ timeout: 10000 });
                }

                const state = await page.evaluate(() => ({
                  heading: document.querySelector("h1")?.textContent?.trim(),
                  dark: document.documentElement.classList.contains("dark"),
                  width: document.documentElement.scrollWidth,
                  viewport: window.innerWidth,
                  alerts: [...document.querySelectorAll('[role="alert"]')]
                    .filter((e) => e.getClientRects().length)
                    .map((e) => e.textContent.trim())
                    .filter(Boolean),
                }));
                if (!state.heading || state.heading === "Page not found") errors.push(`Unexpected heading: ${state.heading}`);
                if (state.dark !== (theme === "dark")) errors.push("Incorrect theme");
                if (state.width > state.viewport + 1) errors.push(`Horizontal overflow: ${state.width}px > ${state.viewport}px`);
                for (const alert of state.alerts) errors.push(`Alert: ${alert}`);
              } catch (error) {
                errors.push(error.message.split("\n")[0]);
              }

              const name = `${label}-${route === "/" ? "overview" : route.slice(1)}`;
              if (errors.length || route === "/" || route === "/logs") {
                await page.screenshot({ path: path.join(output, `${name}.png`), fullPage: false, animations: "disabled" }).catch(() => {});
              }
              const result = { engine, viewport: viewportName, theme, route, errors: [...errors] };
              results.push(result);
              if (errors.length) failures++;
              console.log(`${errors.length ? "FAIL" : "PASS"} ${label} ${route}${errors.length ? ": " + errors.join("; ") : ""}`);
            }

            // Toggle the theme and verify that the preference survives a reload.
            const toggle = page.getByRole("button", { name: `Switch to ${theme === "dark" ? "light" : "dark"} mode` });
            if (await toggle.isVisible()) {
              await toggle.click();
              await page.reload();
              await settle(page);
              const dark = await page.evaluate(() => document.documentElement.classList.contains("dark"));
              if (dark === (theme === "dark")) throw new Error("Theme change did not persist after reload");
              console.log(`PASS ${label} theme persistence`);
            }
          } catch (error) {
            failures++;
            console.log(`FAIL ${label}: ${error.message.split("\n")[0]}`);
            await page.screenshot({ path: path.join(output, `${label}-failure.png`) }).catch(() => {});
          } finally {
            await context.close();
          }
        }
      }
    } finally {
      await browser.close();
    }
  }
  fs.writeFileSync(path.join(output, "results.json"), JSON.stringify(results, null, 2));
  console.log(`${results.length} page checks, ${failures} failures`);
  if (failures) process.exitCode = 1;
}

main().catch((error) => {
  console.error(error);
  process.exitCode = 1;
});

import { createContext, useContext, useEffect, useState, type ReactNode } from "react";
import { Moon, Sun } from "lucide-react";
import { Button } from "@/components/ui/button";
import { site } from "@/config/site";

type Theme = "dark" | "light";
const ThemeContext = createContext<{ theme: Theme; toggle: () => void }>({
  theme: "dark",
  toggle: () => {},
});

export function ThemeProvider({ children }: { children: ReactNode }) {
  // null until the saved preference is read, so the first effect never
  // overwrites the class the inline head script already applied.
  const [theme, setTheme] = useState<Theme | null>(null);
  useEffect(() => {
    let saved: string | null = null;
    try {
      saved = localStorage.getItem(site.appearanceKey);
    } catch {
      /* Storage can be disabled by the browser. */
    }
    setTheme(saved === "light" ? "light" : "dark");
  }, []);
  useEffect(() => {
    if (!theme) return;
    document.documentElement.classList.toggle("dark", theme === "dark");
    document.documentElement.classList.toggle("light", theme === "light");
  }, [theme]);
  const current = theme ?? "dark";
  const toggle = () => {
    const next = current === "dark" ? "light" : "dark";
    setTheme(next);
    try {
      localStorage.setItem(site.appearanceKey, next);
    } catch {
      /* Appearance still works without persistence. */
    }
  };
  return (
    <ThemeContext.Provider value={{ theme: current, toggle }}>{children}</ThemeContext.Provider>
  );
}

export function ThemeToggle() {
  const { theme, toggle } = useContext(ThemeContext);
  const label = `Switch to ${theme === "dark" ? "light" : "dark"} mode`;
  return (
    <Button variant="ghost" size="icon" onClick={toggle} title={label} aria-label={label}>
      {theme === "dark" ? <Sun /> : <Moon />}
    </Button>
  );
}

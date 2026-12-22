// Rspress's default theme in Freqlab Nova's palette and type (@freqlab/nova-theme), with
// Nova's home page, edit links and live demos. Everything is served from the site itself:
// no web fonts, scripts or analytics from anywhere else.
import { Content, usePage } from "@rspress/core/runtime";
import type { MouseEvent } from "react";
import { Layout as BaseLayout } from "@rspress/core/theme-original";
import "./fonts.css";
import "./style.css";

export * from "@rspress/core/theme-original";
export { EditLink } from "./EditLink";
export { HomeFeature, HomeHero } from "./Home";
export { PluginDemo } from "./PluginDemo";

// The home page's markdown (the status note in index.md), under the feature cards.
function HomeContent() {
  const { page } = usePage();
  return page.pageType === "home" ? (
    <div className="nova-home-content">
      <Content />
    </div>
  ) : null;
}

// The first thing Tab reaches: past the navigation and sidebar to the page itself.
// Rspress's layout has no skip link, and its <main> has no id to link to, so this moves focus.
function SkipLink() {
  const skip = (event: MouseEvent) => {
    const target = document.querySelector<HTMLElement>("main, .nova-hero");
    if (!target) return;
    event.preventDefault();
    target.tabIndex = -1;
    target.focus();
  };
  return (
    <a className="nova-skip-link" href="#" onClick={skip}>
      Skip to content
    </a>
  );
}

export function Layout() {
  return <BaseLayout top={<SkipLink />} afterFeatures={<HomeContent />} />;
}

// The home page's hero and feature cards, from the page's frontmatter (index.md). Rspress's
// own render the product name as a gradient and the cards as clickable <article>s; these
// are a heading and real links, so they read and tab like the rest of the site.
import { useFrontmatter } from "@rspress/core/runtime";
import { Button, Link } from "@rspress/core/theme-original";

export function HomeHero() {
  const { frontmatter } = useFrontmatter();
  const hero = frontmatter.hero;
  if (!hero) return null;
  return (
    <section className="nova-hero">
      <h1 className="nova-hero__name">{hero.name}</h1>
      {hero.text && <p className="nova-hero__text">{hero.text}</p>}
      {hero.tagline && <p className="nova-hero__tagline">{hero.tagline}</p>}
      <div className="nova-hero__actions">
        {hero.actions?.map((action) => (
          <Button key={action.link} type="a" href={action.link} theme={action.theme} className="nova-hero__action">
            {action.text}
          </Button>
        ))}
      </div>
    </section>
  );
}

export function HomeFeature() {
  const { frontmatter } = useFrontmatter();
  const features = frontmatter.features;
  if (!features?.length) return null;
  return (
    <ul className="nova-features">
      {features.map((feature) => (
        <li key={feature.title}>
          {feature.link ? (
            <Link href={feature.link} className="nova-features__card">
              <h2>{feature.title}</h2>
              <p>{feature.details}</p>
            </Link>
          ) : (
            <div className="nova-features__card">
              <h2>{feature.title}</h2>
              <p>{feature.details}</p>
            </div>
          )}
        </li>
      ))}
    </ul>
  );
}

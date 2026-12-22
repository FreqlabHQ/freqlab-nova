// "Edit this page" links to the file to edit: the docs/ file a page includes (its
// `source` frontmatter) rather than the few lines of the page itself.
import { useFrontmatter, useI18n, usePage } from "@rspress/core/runtime";
import { IconEdit, Link, SvgWrapper } from "@rspress/core/theme-original";

import { editFile } from "../config/pages.mjs";

export function EditLink({ isOutline }: { isOutline?: boolean }) {
  const { page } = usePage();
  const { frontmatter } = useFrontmatter();
  const text = useI18n()("editLinkText");
  const source = frontmatter.source;
  const path = typeof source === "string" ? source : `site/pages/${String(page._relativePath).replace(/\\/g, "/")}`;
  const href = editFile(path);
  if (!isOutline) {
    return (
      <Link href={href} className="rp-edit-link">
        {text}
      </Link>
    );
  }
  return (
    <Link href={href} className="rp-outline__action-row rp-edit-link">
      <SvgWrapper icon={IconEdit} width="16" height="16" />
      <span>{text}</span>
    </Link>
  );
}

# Amaru Light design system

These pages describe the visual and interaction foundations of the Amaru Light
web page (`web/`). They are written from the code as it is. Treat them as the
source of truth when you design a new screen or add a UI component, and update
them in the same change when the code moves.

The page is a React 19 single-page app built with Vite, TanStack Router (hash
URLs), TanStack Query, Table and Form, Tailwind CSS v4, shadcn components
(`new-york` style) on the `radix-ui` package, and lucide icons. See
[Building the page](../web-ui.md#building-the-page) for how it is built and
embedded in the binary.

## The design board

The visual source of truth is the pen.dev document
[`design/amaru-light.pen`](../../design/amaru-light.pen), page **Design
Foundations**. It holds the same eight foundations as these pages (brand,
tokens, components, design foundation, information architecture, navigation,
guidelines, audit) as swatches, specimens, reusable components, diagrams and
annotated notes, with every token defined as a light/dark variable. These
Markdown pages are its text companion: when the two disagree, fix both.

## Pages

| Page | What it covers |
| --- | --- |
| [Tokens](tokens.md) | Colours, type, spacing, radii, shadows, opacity, breakpoints, motion, icons, themes |
| [Components](components.md) | Every primitive in `web/src/components/ui` and composite in `web/src/components/app` |
| [Principles](principles.md) | Visual identity, density, hierarchy, colour, surfaces, feedback, responsive and accessibility principles |
| [Information architecture](information-architecture.md) | Product areas, entities, workflows, what is implemented |
| [Navigation](navigation.md) | Routes, primary and secondary navigation, palette, access, responsive behaviour |
| [Guidelines](guidelines.md) | Practical rules: which component when, forms, tables, dialogs, states, naming, anti-patterns |
| [Audit](audit.md) | Inconsistencies, duplicated values, missing foundations and prioritized recommendations |

## Sources

- **Tokens:** `web/src/styles/foundations.css` and `web/src/styles/index.css`.
  `foundations.css` is a copy of the Amaru website's
  `../website/app/styles/foundations.css` (the "Amaru design foundations v1").
  The website also renders the tokens on its `/design-system/foundations` page
  (`../website/app/(home)/design-system/foundations/page.tsx`).
- **Brand and writing rules:** `../website/AGENTS.md` (Design foundations) and
  `../website/docs/writing/writing-guidelines.md`.
- **Components:** `web/src/components/ui/*` (primitives), `web/src/components/app/*`
  (app composites), `web/src/features/*` (pages).
- **Routes:** `web/src/routes/*` and `web/src/routeTree.gen.ts`.
- **Entities:** `web/src/lib/api/types.ts` and `web/src/lib/tickets.ts`.

Paths are relative to the repository root. Paths that start with `../website/`
point into the website repository, checked out next to this one.

## How to read these pages

Every statement is one of three kinds, and the pages say which:

- **Observed:** what the code does today, with a `file:line` reference.
- **Inferred:** a decision the code implies but does not write down.
- **Recommended:** a proposal. Recommendations sit in their own sections and
  never change what a token or component table says the code does.

When two parts of the code disagree, the pages record both and name the
**canonical direction** to follow in new work. They do not quietly pick one.

Line numbers drift. When a reference no longer points at the right line, search
for the quoted class or name and fix the reference.

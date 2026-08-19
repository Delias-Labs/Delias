# Noesis — design system

Two surfaces, deliberately different, sharing one colour and one idea.

**The dashboard** is an instrument. You open it to check something or fix
something, and it should feel like a native Apple app: quiet, fast, materially
honest. Nothing on it is trying to persuade you.

**The website** is a statement. It has one job — make a developer believe that
memory belongs to them — and it earns attention with craft rather than volume.

The idea both share: *νόησις*, the act of understanding. Noesis is not a
database, it is the record of what was understood. That is why the visual
language is the language of recorded knowledge — engraved plates, catalogues,
the encyclopedic impulse — rather than the usual dashboard-and-gradient of
developer tools.

---

## 1. Colour

### International Klein Blue

`#002FA7` — Yves Klein's ultramarine. One colour, used almost alone. Klein
painted monochromes; the discipline is the point. Klein blue plus paper plus
ink, and nothing else fighting for attention.

```
--ikb          #002FA7   the brand. Ultramarine, deep, saturated
--ikb-lift     #6A88EE   dark-theme accent (see the trap below)
--ikb-wash     #EEF1FC   tint for fills, chips, selected rows
```

**The trap, and it is unavoidable.** `#002FA7` is a *dark* colour. Measured:
**10.7:1 against white** — superb for text on paper — but **1.8:1 against
`--paper` dark**, which is invisible. Any dark theme therefore cannot use the
real Klein blue as its accent. It must use `--ikb-lift`, which keeps the hue and
raises the luminance.

The lift value is not a matter of taste; it is a floor. Measured against the
dark paper and the dark card respectively:

| candidate | on `#121114` | on `#1A181D` | |
|---|---|---|---|
| `#4361D8` | 3.5:1 | 3.3:1 | fails normal text |
| **`#6A88EE`** | **5.7:1** | **5.3:1** | passes with margin — use this |
| `#8AA3F5` | 7.7:1 | 7.2:1 | safe, but drifting toward periwinkle |

Anything below 4.5:1 fails an accent's only job at body-text size, however
faithful the hue.

Consequence to accept up front: **the true Klein blue only exists in the light
theme.** The dark theme is a translation, not the same painting. Do not try to
force `#002FA7` into dark surfaces to be faithful — it fails the one job an
accent has.

### Neutrals

Warm, paper-like, never the blue-grey default of every SaaS dashboard. The
warmth is what makes the blue read as pigment rather than as a hyperlink.

```
light                                  dark
--paper    #FBFAF8  page               #121114
--surface  #FFFFFF  cards              #1A181D
--line     #E4E0DA  hairlines          #2E2B33
--ink      #17161A  text               #ECE9E4
--muted    #6A645E  secondary          #A09A93
--faint    #97918A  tertiary           #6F6A64
```

### Semantic

Used sparingly; the palette is near-monochrome by intent.

```
--ok       #3F6B46 / #86B58E
--warn     #8A5A2B / #D0A066
--danger   #9B3D2F / #D98676
```

**Rule:** Klein blue never means "success" or "danger". It means *this is
Noesis* — the wordmark, the active tab, a primary action, a selected row.
Overuse turns a signature into wallpaper.

**Every token pair here is measured, not eyeballed.** Ink on paper is 17.3:1
light and 15.5:1 dark; `--muted` on paper is 5.6:1. Any new colour is checked
before it ships — a palette that looks right on the designer's display and
fails at 5.6:1 for someone else is not a palette, it is a preference.

---

## 2. Type

### Website — the fashion-brand register

The pairing that reads as a house rather than a template: a high-contrast
display face for headlines, a neutral grotesque for everything else. The
contrast between them *is* the design.

| Role | Face | Notes |
|---|---|---|
| Display | **Bodoni Moda** (free, OFL) or **GT Sectra / Canela** (licensed) | Didone: hairline serifs, extreme thick–thin. Set large, tight, and rarely |
| Text | **Inter** (free, OFL) or **Söhne / ABC Diatype** (licensed) | Neutral, invisible, excellent at small sizes |
| Detail | Display face in **small caps, letterspaced ~0.12em** | Section labels, captions, plate numbers |

If the budget allows exactly one licensed face, buy the display one. Headlines
are where a brand is recognised; body text is where it is read.

**Setting rules that carry the register:**
- Headlines at 56–96px, `letter-spacing: -0.02em`, `line-height: 1.05`.
  Didones need to be big; small didone is just spindly.
- Measure 62–72 characters. Never full-bleed paragraphs.
- Numerals: oldstyle in prose, lining tabular in tables.
- Never bold a didone to add emphasis — go larger or go small-caps.

### Dashboard — the system register

**The dashboard fetches nothing from the network.** That is enforced by a test
(`the_dashboard_is_served_whole_from_the_binary`), and it is a real product
property: the dashboard works on a plane, and nothing about a user's memory is
disclosed to a font CDN by opening it.

So: the system stack, which on the target audience's machines *is* San
Francisco, and looks native for free.

```css
font-family: ui-sans-serif, -apple-system, "SF Pro Text", "Segoe UI", Roboto, sans-serif;
font-family: ui-monospace, "SF Mono", SFMono-Regular, Menlo, monospace;  /* paths, ids */
```

One allowed exception: the wordmark. A subset of the display face containing
only the letters of "Noesis" is ~3–5 KB as base64 woff2 and can be inlined
without breaking the no-network rule. Brand presence for the price of one
small icon.

---

## 3. Material — glass, and where it must not go

Apple's current language is layered translucency: a material that samples what
is behind it, blurs and saturates it, and is edged by a hairline and a
specular highlight.

### Matte glass — the workhorse

```css
.glass {
  background: color-mix(in oklab, var(--surface) 72%, transparent);
  backdrop-filter: blur(24px) saturate(180%);
  border: 1px solid color-mix(in oklab, var(--ink) 8%, transparent);
  box-shadow:
    inset 0 1px 0 color-mix(in oklab, white 40%, transparent),  /* specular top edge */
    0 8px 32px color-mix(in oklab, var(--ink) 8%, transparent);
}
```

The inset top highlight is what separates glass from "a semi-transparent div".
It is one line and it does most of the work.

### Liquid glass — deliberately not implemented

True liquid glass refracts: the material bends what is behind it, and the
distortion moves. On the web that requires an SVG displacement filter or WebGL
per surface. Both are affordable on a marketing page and wrong in a dashboard —
they cost GPU continuously, and the dashboard's budget is a daemon that must
stay invisible on a laptop running an IDE and a browser.

**Verdict:** matte glass in the app, liquid effects only on the website hero,
where one canvas is a fair price for a first impression.

### Where glass belongs

| Surface | Material | Why |
|---|---|---|
| Header, tab bar | matte glass, sticky | Chrome should float above content — this is what glass is *for* |
| Sheets, popovers, dialogs | matte glass | Temporary layers that must read as above, not beside |
| Memory cards, table rows | **solid** `--surface` | Never glass |
| Page background | solid `--paper` | Never glass |

**The rule that prevents this redesign from making the product worse:**
glass goes on *chrome*, never under *content*. Text over a blurred, moving
backdrop is harder to read, and the memory list is the one thing that must be
effortless to read. A dashboard where facts are hard to scan has failed at its
only job, however beautiful the header.

Also practical: `backdrop-filter` is GPU work per layer per frame. A handful of
chrome layers is free; sixty glass cards in a scrolling list will drop frames on
an integrated GPU.

### Restraint

- Radii: 10px controls, 14px cards, 20px sheets. One family, no 4px/24px mix.
- Shadows: one soft ambient shadow. No stacked coloured glows.
- Motion: 150–200ms, `cubic-bezier(0.32, 0.72, 0, 1)`. Everything respects
  `prefers-reduced-motion`.
- Never animate `blur()` — it repaints the whole layer.

---

## 4. Engravings

### Why they belong here and are not decoration

Copperplate and steel engraving — 17th–19th century anatomical, botanical,
astronomical and mechanical plates — is the visual language of *systematically
recorded knowledge*. Which is what Noesis does. The reference is not "antiquity
because it looks expensive"; it is the iconography of a mind cataloguing what
it has understood.

Subjects that carry meaning rather than mood:
- **Anatomical plates of the head and brain** — memory, the seat of noesis
- **Astronomical charts and orreries** — systems retaining their state
- **Botanical taxonomies** — classification, typing, supersede
- **Cabinets of curiosities, card catalogues, indexes** — retrieval

### Treatment

Klein's monochrome move, applied to found imagery. Duotone every plate into
ultramarine — never leave it sepia, never use more than one ink.

```css
.plate {
  filter: grayscale(1) contrast(1.15);
  mix-blend-mode: multiply;          /* light theme */
  /* dark theme: screen, and invert the plate first */
}
```

Or bake a proper duotone: map black → `#002FA7`, white → `--paper`.

- Plates sit large, cropped hard, often bleeding off one edge. Never a small
  centred illustration with a caption — that reads as clip art.
- One plate per section at most. The engraving is the punctuation, not the text.
- Sources are public domain: Rijksmuseum, Biodiversity Heritage Library, NYPL
  Digital Collections, Internet Archive. **Record provenance for each plate in
  the repository** — a product about provenance cannot be careless about its own.

---

## 5. Layout

**Website.** Single column, generously spaced, vertical rhythm on an 8px scale
with section breaks at 120–200px. Content max-width 720px for prose, plates
allowed to bleed full width. Hairline rules (1px, `--line`) as section
separators — engraved, not boxed. No cards, no shadow-stacked feature grids.

**Dashboard.** Content max-width 900px, single column. Density is the goal: a
person is scanning facts, not admiring layout. Filters and search in a sticky
glass toolbar; the list below it plain and solid.

**Pricing page.** The one place where a table is honest. Klein blue only on the
recommended tier. No "most popular" ribbons, no strikethrough theatrics — the
tiers already differ by *whose compute pays*, which is a real distinction and
should be stated as one.

---

## 6. Voice

The copy is part of the design and is held to the same restraint.

- State the mechanism, not the marvel. "Your agent forgets everything at
  compaction" beats "AI-powered memory intelligence".
- Never claim what is not built. The README's status table is a design element.
- Numbers over adjectives: "99% of a transcript is discarded before a model
  sees it" is the argument; "efficient" is not.
- No exclamation marks. No "🚀". The engravings do the flourish.

---

## 7. Open questions

- Display typeface not chosen: free (Bodoni Moda) versus licensed (GT Sectra,
  Canela). A licence is a few hundred dollars and is the single highest-leverage
  purchase in the brand.
- Whether the dashboard gets the inlined wordmark subset, or stays entirely
  system-font.

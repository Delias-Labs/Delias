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
--ikb      #002FA7   the brand. Ultramarine, deep, saturated
--on-ikb            the ink that belongs on it (see below — it is not always white)
```

**The trap.** `#002FA7` is a *dark* colour. Measured: **10.7:1 against white** —
superb for text on paper — but **1.8:1 against a near-black page**, which is
invisible. So a conventional dark theme cannot use the real Klein blue as its
accent at all. It has to lighten it, and the floor is not a matter of taste:

| candidate | on `#121114` | on `#1A181D` | |
|---|---|---|---|
| `#4361D8` | 3.5:1 | 3.3:1 | fails normal text |
| `#6A88EE` | 5.7:1 | 5.3:1 | passes — and on it *white* text falls to 3.3:1 |
| `#8AA3F5` | 7.7:1 | 7.2:1 | safe, but drifting toward periwinkle |

The bottom of that table is where the conventional answer runs out. A lightened
blue passes as text but can no longer carry white on top of it, so filled
buttons need dark ink, and by then the colour on screen is a periwinkle that
Klein never mixed. The dark theme would be a translation of the painting rather
than the painting.

**So the dashboard does not lighten the blue — it inverts the page.** In dark
mode the field *becomes* `#002FA7` and the ink turns white. The real pigment
survives at full strength, at 10.7:1, and the accent role passes to white:

```
                 light theme          dark theme (the field)
--paper          #FBFAF8              #002FA7
--ink            #17161A              #FFFFFF
--ikb            #002FA7              #FFFFFF   the accent inverts with the ground
--on-ikb         #FFFFFF              #002FA7
```

This is why `--on-ikb` exists as a token rather than a hardcoded white: the
accent and the ink on it swap places between themes.

Consequence to accept up front: **the dashboard has no near-black theme.** Dark
mode is a blue monochrome, which is a stronger reading of Klein than a dimmed
grey one, and it makes the two surfaces rhyme — the website is a blue field by
day, the dashboard becomes one by night.

### The website is a blue field, not a white page

This is the single most important correction to make against the reference:
the site does not put blue accents on paper. **Blue is the ground.** White type
sits on full-strength ultramarine, and content panels invert to white with blue
type. Nothing is tinted, nothing is 40% opacity — one ink, two directions.

That works because both directions are legible at full strength. Measured:

| | white on blue | blue on white |
|---|---|---|
| `#002FA7` true IKB | **10.7:1** | **10.7:1** |
| `#1F1FE0` reference-like | 9.0:1 | 9.0:1 |

**Recommendation: keep the true `#002FA7`.** The reference's blue is brighter
and more electric; ours being deeper is a difference worth having, and it is the
actual Klein pigment rather than a web approximation of it. It also buys the
most contrast of any candidate, in both directions.

The dashboard's light theme is the opposite: paper ground, blue used sparingly
— a marketing page should announce itself, an instrument should not. Its dark
theme, though, arrives at the same blue field from the other direction (see
below), which is a coincidence worth keeping rather than designing away.

### Neutrals — light theme only

Warm, paper-like, never the blue-grey default of every SaaS dashboard. The
warmth is what makes the blue read as pigment rather than as a hyperlink.

```
--paper    #FBFAF8  page
--surface  #FFFFFF  cards
--line     #E4E0DA  hairlines
--ink      #17161A  text          17.3:1 on paper
--muted    #6A645E  secondary      5.6:1
--faint    #97918A  tertiary       3.9:1 — labels and captions only
```

The dark theme has no neutrals at all. Its surfaces are the pigment at two
values, and its greys are white at reduced opacity over that pigment — measured
against the *card*, which is lighter than the field and therefore the harder
test:

```
--paper    #002FA7  the field
--surface  #0F3CB0  cards — white 6% over the field
--line     #3358B9  hairlines
--ink      #FFFFFF  text          10.7:1 field / 9.2:1 card
--muted    #CBD3ED  secondary      7.2 / 6.1
--faint    #ADBCE3  tertiary       5.6 / 4.8
```

Note where the first draft of this would have failed: `--faint` at white 60%
measures 4.7:1 on the field and passes, but **4.1:1 on a card** and does not.
Checking against the page alone is not checking.

### Semantic

Used sparingly; the palette is near-monochrome by intent.

```
--ok       #3F6B46 / #A8E6B8      7.5:1 on the field
--danger   #9B3D2F / #FFB3A7      6.2:1
```

**There is no amber.** The dashboard's only recurring "attention" state is
extraction being paused, and amber made it the loudest thing on a near-
monochrome page while saying the wrong thing: nothing has gone wrong, the setup
is unfinished, and there is an action that clears it. So attention is expressed
by **inversion instead of hue** — a solid block of the accent with the ink that
belongs on it. Blue block with white type on paper; white block with blue type
on the field. One rule, both themes, no third colour.

**Rule:** Klein blue never means "success" or "danger". It means *this is
Noesis* — the wordmark, the active tab, a primary action, a selected row — and,
by the paragraph above, a state that needs a decision rather than a rescue.
Overuse turns a signature into wallpaper.

**Every token pair here is measured, not eyeballed.** Any new colour is checked
before it ships — a palette that looks right on the designer's display and
fails at 4.1:1 for someone else is not a palette, it is a preference.

---

## 2. Type

### Website — three registers, all free

The reference does not use two faces, it uses **three registers**, and the
tension between them is the whole design: a couturier's serif shouting, a
technician's monospace muttering, and almost no neutral sans at all.

Everything below is OFL-licensed and free. Buy a face later if the brand earns
it; nothing here looks cheap.

| Register | Face | Where |
|---|---|---|
| **Display** | **Instrument Serif** (OFL) | Headlines, prices, page titles. All-caps, huge, tight |
| **Technical** | **IBM Plex Mono** (OFL) | Nav, labels, feature lists, buttons, code. Uppercase, letterspaced |
| **Text** | **Inter** (OFL) | Only running prose. Should be almost invisible on the page |

**Why Instrument Serif.** The reference's display face has sharp wedge serifs,
extreme thick–thin, and a slightly condensed all-caps fit. That is not a Didone
(Bodoni's serifs are flat hairlines, and it goes spindly at display size) — it
is the sharper "fashion serif" family. Instrument Serif is the closest free
face to it, and it was drawn for exactly this: large, tight, display-only.
Alternatives if it feels wrong: **Fraunces** (variable, with a `WONK` axis for
more character) or **Bodoni Moda** for a colder, more classical read.

**Why monospace matters more than expected.** In the reference the mono carries
nav, tier names, feature lists, and buttons — it is doing most of the work. It
is what makes the page read as an *instrument catalogue* rather than a startup
landing page, and it is the bridge to the product, which is a CLI. IBM Plex
Mono has the institutional character this wants; Space Mono is the quirkier
option if it feels too sober.

**Setting rules:**
- Display: 56–120px, `letter-spacing: -0.01em`, `line-height: 0.95`, uppercase.
  Set it tight enough that lines almost touch — that density is the look.
- Mono labels: 11–13px, **uppercase, `letter-spacing: 0.1em`**. The tracking is
  not optional; without it the register collapses into "code font".
- Prose: Inter, 16–18px, measure 62–72 characters, and use it as little as
  possible. Every paragraph that could be a mono label should be one.
- Numerals in pricing: display face, huge, with the mono unit beneath
  (`$20` / `PER MONTH`).
- Never bold the display serif. Go larger, or go mono.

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

Section 3 is entirely about the dashboard. **No glass, no blur and no rounded
corners appear on the website** — it is flat print, and the two surfaces are
meant to look like different objects.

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

### Treatment — 1-bit, dithered, not duotone

This is the detail that makes or breaks the look, and it is easy to get wrong
by being too gentle. The plates are **reduced to one bit**: pure blue and pure
white, no midtones at all. Every intermediate grey becomes a *dither pattern* —
a field of dots that reads as tone from a distance and as pixels up close.

A smooth duotone plate looks like a stock photo with a colour filter. A
dithered plate looks like something printed, and it agrees with the monospace
and the hairline rules instead of fighting them.

Bake it once, offline, and ship the result — do not try to do this in CSS:

```sh
# atkinson dithering to a 2-colour palette, then colourise
magick plate.jpg -colorspace gray -normalize \
  -ordered-dither o8x8 \
  -fill '#002FA7' -opaque black -fill white -opaque white \
  plate.png
```

Try both `-ordered-dither o8x8` (regular halftone grid, more mechanical) and
`-dither FloydSteinberg -colors 2` (organic grain, more like intaglio). Pick per
plate; the grid usually wins on portraits, the grain on landscapes.

- Ship **PNG, not SVG** — dithered bitmaps are what this is. Keep them under
  ~200 KB each; 1-bit PNGs compress extremely well.
- Plates sit large, cropped hard, often bleeding off one edge. Never a small
  centred illustration with a caption — that reads as clip art.
- On a blue section the plate inverts: blue becomes the page, white the ink.
- One plate per section at most. The engraving is the punctuation, not the text.
- Sources are public domain: Rijksmuseum, Biodiversity Heritage Library, NYPL
  Digital Collections, Internet Archive. **Record provenance for each plate in
  the repository** — a product about provenance cannot be careless about its own.

---

## 5. Layout

**Website.** Single column, generously spaced, vertical rhythm on an 8px scale
with section breaks at 120–200px. Content max-width 720px for prose, plates
allowed to bleed full width. Hairline rules (1px) as section separators —
engraved, not boxed. No cards, no shadow-stacked feature grids.

**Sharp corners. `border-radius: 0` everywhere on the site.** Not 4px, not 2px.
The rounded corners specified for the dashboard belong to the dashboard; a
rounded corner on the website would make it look like a web app, which is the
one thing it must not look like.

### The technical furniture

The reference's personality lives in five small devices, all cheap to build and
all of which do real work. Use them; do not invent decorative substitutes.

| Device | What it is | What it does |
|---|---|---|
| **Bracket numbering** | `[1] MEMORY  [2] PRICING  [3] DOCS` in mono | Nav that reads as an index, not a menu |
| **Dotted leaders** | `LOCAL EXTRACTION · · · · · · · · INCLUDED` | Feature lists as a ledger; the eye tracks the row |
| **Inverted label boxes** | White box, blue mono caps, tight padding | Section markers on a blue field |
| **Registration marks** | `⌐` brackets in the four page corners | Frames the page as a printed plate |
| **Hairline rules** | 1px, full bleed, between every section | Structure without boxes |

Dotted leaders are one line of CSS and worth more than any illustration:

```css
.row { display: flex; align-items: baseline; gap: .5rem; }
.row::after {                     /* the leader itself */
  content: ""; flex: 1;
  border-bottom: 1px dotted currentColor; opacity: .5;
  transform: translateY(-.25em);
}
```

**Alternating fields.** Sections alternate blue-ground and white-ground down the
page. Full bleed, hard edge, no gradient between them — the switch itself is the
section break, and it does the work a decorative divider would do badly.

**Dashboard.** Content max-width 900px, single column. Density is the goal: a
person is scanning facts, not admiring layout. Filters and search in a sticky
glass toolbar; the list below it plain and solid.

**The map.** A radial tree over `subject`, drawn as hand-written SVG rather than
with a library: the dashboard is forbidden from fetching anything, and a
400 KB graph library inlined into a 17 KB page to draw a few hundred dots is
not a trade worth making. A tree layout is forty lines.

It inherits the tokens, so the light theme reads as a diagram on paper and the
blue field turns it into a star chart — which is the engraving language of the
website arriving in the app by accident rather than by decoration.

Two rules keep it from becoming ornament. It encodes only what is measured —
subject, count, active or superseded — and **never colour by category**, since
blue means *this is Noesis* and a palette of type colours would spend the
signature on a legend. And every node is a way back to the list: the map is
navigation, not a picture of the data.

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

- **Everything ships free for now** (Instrument Serif + IBM Plex Mono + Inter,
  all OFL). A licensed display face — GT Sectra, Canela, Ogg — is the single
  highest-leverage purchase in the brand, but it is a purchase to make when the
  brand is earning, not before. Self-host the free faces rather than linking
  Google Fonts: one fewer third party on a privacy product's landing page, and
  it removes a GDPR question we would otherwise have to answer.
- Whether the dashboard gets the inlined wordmark subset, or stays entirely
  system-font.
- Which dither — ordered grid or Floyd–Steinberg — becomes the house texture.
  Decide by making both on one real plate, not in the abstract.

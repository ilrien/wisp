# Dusk

Use `/settings welcome dusk` to preview this portrait and `/settings welcome classic` to restore the logo.

![Dusk at 116 columns](dusk.png)

The built-in imagegen tool generated the original illustration with this prompt.

> A premium retro PC-98 pixel art splash sprite for a terminal coding assistant. Wide landscape 2:1 composition, flat solid pure black background. Center a striking closeup bust of an adult anime woman in right-facing profile, eye open focused, mint illuminated face, short choppy midnight blue bob swept to left with long dynamic windswept ribbons of hair trailing away into horizontal cyan glitch pixels. Futuristic large headphones with a luminous turquoise concentric ring and small vermilion detail, black high collar tech jacket. Behind her a large flat warm coral red setting sun disk broken by a few horizontal black scanline cuts near its base. Sparse four point stars and horizontal speed streaks either side. Strong silhouette, graphic bold large pixel clusters, iconic, designed to be legible at 112 by 56 pixels, limited 12-color palette teal turquoise pale mint, dark navy, lilac shadows and coral. Black margin all around, head fully inside canvas. No text, no letters, no UI, no lettering, no watermark.

The renderer embeds two row-major RGB24 files under `crates/tuilib/src`.
FFmpeg scaled the original with Lanczos to 116 × 58 and 60 × 30 pixels.
Each terminal cell holds a vertical pair of pixels. The preview above
shows the larger asset at 7× magnification with its original black matte.

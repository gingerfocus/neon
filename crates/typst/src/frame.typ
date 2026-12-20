// Typst's HTML leaves out what is drawn, such as the lines of a diagram from CeTZ.
// What has a fixed size is laid out as on paper instead, and becomes an SVG image.
#let fixed(size) = type(size) == length or type(size) == relative and size.ratio == 0%
#let drawn(it, wrap) = context {
  if target() == "html" and fixed(it.width) and fixed(it.height) {
    wrap(html.frame(it))
  } else { it }
}
#show block: it => drawn(it, body => body)
#show box: it => drawn(it, box)

// It leaves out `layout` too, which asks how much room there is: as much as the text
// in page.css has, at the usual size.
#show layout(_ => none).func(): it => context {
  if target() == "html" { (it.func)((width: 14cm, height: 20cm)) } else { it }
}

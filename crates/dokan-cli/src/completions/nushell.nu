  # Complete operands using Dokan's local completion endpoint.
  def "dokan completion literal" [word: string] {
    let length = ($word | str length)
    let quote = ($word | str substring 0..0)
    if $length >= 2 and ($quote in ["'" '"' '`']) and ($word | str ends-with $quote) {
      $word | str substring 1..-2
    } else { $word }
  }

  def "dokan completion words" [place: record] {
    let head = ($place.command | first | split row " " | skip 1)
    $head | append ($place.command | skip 1) | each {|word|
      if ($word | str starts-with "--root=") {
        "--root=" + (dokan completion literal ($word | str substring 7..))
      } else { dokan completion literal $word }
    }
  }

  def "dokan complete" [place: record, buffer: string] {
    let head = ($place.command | first | split row " " | skip 1)
    let args = (dokan completion words $place)
    if ($args | is-empty) { return null }
    let index = if $place.cursor < ($buffer | str length --utf-8-bytes) {
      let prefix = ($buffer | encode utf-8 | bytes at 0..<$place.cursor | decode utf-8 | commandline complete --input)
      ($prefix.place.command | length) + ($head | length) - 2
    } else { ($args | length) - 1 }
    let editor = (try { commandline | default "" } catch { "" })
    let args = if ($editor | str starts-with $buffer) and ($editor | str length --utf-8-bytes) > ($buffer | str length --utf-8-bytes) and ($args | length) <= ($index + 1) {
      let full = ($editor | commandline complete --input)
      if $full.place.command.0 == $place.command.0 {
        $args | append (dokan completion words $full.place | skip ($index + 1))
      } else { $args }
    } else { $args }
    let results = (try { ^dokan __complete $index ...$args | lines | default [] } catch { [] })
    if ($results | any {|value| $value == "__dokan_fallback" }) { return null }
    {options: {filter: false, cache: false}, completions: $results}
  }

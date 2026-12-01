//! Naming conventions: `BlogPost` is stored in `blog_posts` and bound by `{blog_post}`.

pub(crate) fn snake(name: &str) -> String {
    let mut snake = String::new();
    let chars: Vec<char> = name.chars().collect();
    for (index, &character) in chars.iter().enumerate() {
        if character.is_uppercase() {
            let previous_lower =
                index > 0 && (chars[index - 1].is_lowercase() || chars[index - 1].is_ascii_digit());
            let next_lower = chars.get(index + 1).is_some_and(|next| next.is_lowercase());
            let previous_upper = index > 0 && chars[index - 1].is_uppercase();
            if index > 0 && (previous_lower || (previous_upper && next_lower)) {
                snake.push('_');
            }
            snake.extend(character.to_lowercase());
        } else {
            snake.push(character);
        }
    }
    snake
}

pub(crate) fn plural(word: &str) -> String {
    let irregular = [
        ("person", "people"),
        ("child", "children"),
        ("man", "men"),
        ("woman", "women"),
        ("mouse", "mice"),
        ("goose", "geese"),
    ];
    for (singular, plural) in irregular {
        if let Some(stem) = word.strip_suffix(singular) {
            return format!("{stem}{plural}");
        }
    }
    for uncountable in [
        "data",
        "media",
        "news",
        "series",
        "species",
        "equipment",
        "information",
    ] {
        if word.ends_with(uncountable) {
            return word.to_owned();
        }
    }
    if let Some(stem) = word.strip_suffix('y')
        && !stem.ends_with(['a', 'e', 'i', 'o', 'u'])
    {
        return format!("{stem}ies");
    }
    if word.ends_with(['s', 'x', 'z']) || word.ends_with("ch") || word.ends_with("sh") {
        return format!("{word}es");
    }
    format!("{word}s")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collections_are_plural_snake_case() {
        assert_eq!(plural(&snake("Post")), "posts");
        assert_eq!(plural(&snake("BlogPost")), "blog_posts");
        assert_eq!(plural(&snake("Category")), "categories");
        assert_eq!(plural(&snake("Address")), "addresses");
        assert_eq!(plural(&snake("Person")), "people");
        assert_eq!(plural(&snake("HTTPLog")), "http_logs");
        assert_eq!(plural(&snake("Day")), "days");
    }
}

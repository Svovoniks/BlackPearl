//! Category searches use contrasts between descriptions of the same kind.
//! The result is one CLIP text vector. No per-file labels,
//! face identifiers or extra inference during indexing are needed.

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Subject {
    Person,
    Man,
    Woman,
    Child,
    Girl,
    Boy,
}

impl Subject {
    // Only match the entire request. In particular, keep the other words
    // in descriptions like "a man playing the piano" and "girl on a bike".
    pub fn parse(lowercase: &str) -> Option<Self> {
        let words = lowercase.trim();
        let term = match words.split_once(' ') {
            Some(("a" | "the" | "un" | "une" | "una" | "el" | "la" | "le", rest)) => rest.trim(),
            _ => words,
        };
        Some(match term {
            "person" | "people" | "human" | "humans" | "human being" | "human beings"
            | "человек" | "люди" | "человека" | "людей" | "personne" | "personnes" | "gens"
            | "persona" | "personas" | "gente" | "menschen" | "mensch" | "人" | "人物" | "人们" => {
                Self::Person
            }
            "man" | "men" | "guy" | "guys" | "gentleman" | "gentlemen" | "мужчина" | "мужчины"
            | "парень" | "парни" | "мужик" | "мужики" | "homme" | "hommes" | "hombre"
            | "hombres" | "mann" | "männer" | "男人" | "男性" => Self::Man,
            "woman" | "women" | "lady" | "ladies" | "женщина" | "женщины" | "девушка"
            | "девушки" | "femme" | "femmes" | "mujer" | "mujeres" | "frau" | "frauen" | "女人"
            | "女性" => Self::Woman,
            "child" | "children" | "kid" | "kids" | "ребёнок" | "ребенок" | "дети" | "enfant"
            | "enfants" | "kind" | "kinder" | "niños" | "小孩" | "孩子" | "儿童" => {
                Self::Child
            }
            "girl" | "girls" | "little girl" | "little girls" | "девочка" | "девочки" | "fille"
            | "filles" | "niña" | "niñas" | "mädchen" | "女孩" | "小女孩" => Self::Girl,
            "boy" | "boys" | "little boy" | "little boys" | "мальчик" | "мальчики" | "garçon"
            | "garçons" | "niño" | "junge" | "jungen" | "男孩" | "小男孩" => Self::Boy,
            _ => return None,
        })
    }

    pub fn prompts(self) -> impl Iterator<Item = (&'static str, f32)> {
        // Balance singular and plural prompts. Contrasting objects and
        // animals helps distinguish real people from other subjects.
        const PEOPLE: &[&str] = &["a photo of a person", "a photo of people"];
        const OTHER: &[&str] = &[
            "a photo of an object",
            "a photo of an animal",
            "a photo of something",
        ];
        const MEN: &[&str] = &["a photo of a man", "a photo of men"];
        const WOMEN: &[&str] = &["a photo of a woman", "a photo of women"];
        const CHILDREN: &[&str] = &[
            "a photo of a child",
            "a photo of children",
            "a child",
            "a group of kids",
        ];
        const GIRLS: &[&str] = &["a little girl", "a girl"];
        const BOYS: &[&str] = &["a little boy", "a boy"];

        // Preserve evidence for a human subject. Narrower searches also
        // contrast the requested description with related descriptions.
        let weights = match self {
            Self::Person => [1., -1., 0., 0., 0., 0., 0.],
            Self::Man => [1., -1., 0.6, -0.4, -0.2, 0., 0.],
            Self::Woman => [1., -1., -0.4, 0.6, -0.2, 0., 0.],
            Self::Child => [-0.5, -0.5, 0., 0., 1., 0., 0.],
            Self::Girl => [-0.5, -0.5, 0., 0., 1., 0.5, -0.5],
            Self::Boy => [-0.5, -0.5, 0., 0., 1., -0.5, 0.5],
        };
        [PEOPLE, OTHER, MEN, WOMEN, CHILDREN, GIRLS, BOYS]
            .into_iter()
            .zip(weights)
            .filter(|(_, w)| *w != 0.)
            .flat_map(|(group, w)| {
                group
                    .iter()
                    .map(move |&text| (text, w / group.len() as f32))
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn categories_require_a_complete_query() {
        for (words, expected) in [
            ("a man", Subject::Man),
            ("men", Subject::Man),
            ("люди", Subject::Person),
            ("человек", Subject::Person),
            ("девочка", Subject::Girl),
            ("niña", Subject::Girl),
            ("男孩", Subject::Boy),
            ("children", Subject::Child),
            ("femmes", Subject::Woman),
        ] {
            assert_eq!(Subject::parse(words), Some(expected));
            assert!(expected.prompts().map(|(_, w)| w).sum::<f32>().abs() < 1e-6);
        }
        for phrase in [
            "a man with a tripod",
            "girl.jpg",
            "woman at a desk",
            "snowman",
            "people on a boat",
        ] {
            assert_eq!(Subject::parse(phrase), None);
        }
    }
}

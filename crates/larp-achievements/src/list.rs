//! The title's achievements: their numbers, names, points, and what each asks for, in words of
//! our own. No picture of the title's: [`crate::art`] has one of ours for each.
//!
//! The title names an achievement by its number alone; the names are the service's. The order
//! here is the game's own (as the players' lists have it, the one for all the others first), and
//! the numbers follow it from the second one on. Checked against build 1.0.2.1 on 2026-12-21 with
//! a save at 8% of the game: it sent 1 as earned (the first mission) and 13, 15, 27, 30, 31, 34, 41
//! and 47 as on their way (8, 22, 5, 1, 4, 26, 7 and 1%), all ones that are counted. The number of
//! the first one (55) is not seen yet.

/// A text in the languages the list has; the others show the English one.
#[derive(Debug, Clone, Copy)]
pub struct Text {
    pub en: &'static str,
    pub pt: &'static str,
    pub es: &'static str,
}

impl Text {
    /// The text for a language's tag (`pt-BR`, `es`, ...).
    pub fn of(&self, tag: &str) -> &'static str {
        match tag.get(..2).unwrap_or(tag).to_ascii_lowercase().as_str() {
            "pt" => self.pt,
            "es" => self.es,
            _ => self.en,
        }
    }
}

/// PlayStation's grades, which tell the rare ones apart better than the points do.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Grade {
    Bronze,
    Silver,
    Gold,
    Platinum,
}

impl Grade {
    /// Its colour (sRGB).
    pub fn colour(self) -> (u8, u8, u8) {
        match self {
            Grade::Bronze => (0xE0, 0x93, 0x5C),
            Grade::Silver => (0xC9, 0xD3, 0xE0),
            Grade::Gold => (0xFF, 0xC8, 0x57),
            Grade::Platinum => (0x9F, 0xE4, 0xFF),
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Achievement {
    /// The title's number for it.
    pub id: u32,
    /// Its name as the service has it in English, and in Brazilian Portuguese.
    pub name: &'static str,
    pub name_pt: &'static str,
    pub about: Text,
    pub grade: Grade,
    pub points: u16,
    /// Not to be told before it is earned (it gives the story away).
    pub secret: bool,
}

impl Achievement {
    /// Its name for a language's tag (`pt-BR`, ...): the ones there is no name in show the English.
    pub fn name_in(&self, tag: &str) -> &'static str {
        if tag.get(..2).is_some_and(|t| t.eq_ignore_ascii_case("pt")) { self.name_pt } else { self.name }
    }
}

/// The achievement of number `id`; none for a number the list does not know.
pub fn by_id(id: u32) -> Option<&'static Achievement> {
    LIST.iter().find(|a| a.id == id)
}

use Grade::{Bronze, Gold, Platinum, Silver};

/// What a secret one whose condition nobody has confirmed says.
const UNKNOWN: Text = Text {
    en: "A secret one: what it asks for is not confirmed yet.",
    pt: "Secreta: ainda não se sabe ao certo o que ela pede.",
    es: "Secreta: aún no se sabe con certeza qué pide.",
};

const fn a(id: u32, name: &'static str, name_pt: &'static str, grade: Grade, points: u16, secret: bool, about: Text) -> Achievement {
    Achievement { id, name, name_pt, about, grade, points, secret }
}
const fn t(en: &'static str, pt: &'static str, es: &'static str) -> Text {
    Text { en, pt, es }
}

/// Every achievement, in the game's order.
#[rustfmt::skip]
pub const LIST: &[Achievement] = &[
    a(55, "Vice Got a Price!", "Vice City cobra caro!", Platinum, 0, false, t("Earn every other achievement.", "Ganhe todas as outras conquistas.", "Consigue todos los demás logros.")),
    a(1, "Just Like Paradise", "Vivendo no paraíso", Bronze, 5, true, t("Finish the mission Gone Fishing.", "Termine a missão “Tá nervoso? Vai pescar”.", "Termina la misión Gone Fishing.")),
    a(2, "Paradise Lost", "Paraíso perdido", Bronze, 20, true, t("Finish chapter 1.", "Termine o capítulo 1.", "Termina el capítulo 1.")),
    a(3, "T**s Ass Drug Money", "T***, rabeta, droga e grana", Bronze, 20, true, t("Finish chapter 2.", "Termine o capítulo 2.", "Termina el capítulo 2.")),
    a(4, "Vice City, Baby!", "Vice City, baby!", Bronze, 20, true, t("Finish chapter 3.", "Termine o capítulo 3.", "Termina el capítulo 3.")),
    a(5, "Top Of The World, Ma", "No topo do mundo", Bronze, 20, true, t("Finish chapter 4.", "Termine o capítulo 4.", "Termina el capítulo 4.")),
    a(6, "You Gotta Know When to Get Off", "Tem que saber a hora de sair", Gold, 50, true, t("Finish the story's last mission.", "Termine a última missão da história.", "Termina la última misión de la historia.")),
    a(7, "Trust", "Confia", Bronze, 10, true, t("Finish the mission Breakfast Run.", "Termine a missão “Café da manhã pra viagem”.", "Termina la misión Breakfast Run.")),
    a(8, "Break the Bank", "Fechando a conta", Bronze, 25, true, t("Finish the mission The Cartel Heist.", "Termine a missão “Golpe do cartel”.", "Termina la misión The Cartel Heist.")),
    a(9, "Family Matters", "Questões de família", Bronze, 15, true, t("Finish the mission Child's Play.", "Termine a missão “Brincadeira de criança”.", "Termina la misión Child's Play.")),
    a(10, "DWNFALL", "DWNGRADE", Bronze, 15, true, t("Finish the mission Headliners.", "Termine a missão “Atrações principais”.", "Termina la misión Headliners.")),
    a(11, "Hi-Jacked", "Extraviado", Bronze, 25, true, t("Finish the mission VCIA Takedown.", "Termine a missão “Turbulência no Aeroporto de Vice City”.", "Termina la misión VCIA Takedown.")),
    a(12, "Snow Storm", "Empoderado", Bronze, 25, true, t("Finish the mission Operation Savage Glory.", "Termine a missão “Operação glória brutal”.", "Termina la misión Operation Savage Glory.")),
    a(13, "A Long Road", "Longa estrada", Gold, 100, false, t("Reach 100% of the game.", "Chegue a 100% do jogo.", "Llega al 100 % del juego.")),
    a(14, "Cunning Stunts", "Manobras e crânios rachados", Silver, 40, false, t("Pull off 250 stunts.", "Faça 250 manobras.", "Haz 250 acrobacias.")),
    a(15, "Master of None", "Pau pra toda obra", Bronze, 20, false, t("Try every kind of activity once.", "Experimente cada tipo de atividade uma vez.", "Prueba cada tipo de actividad una vez.")),
    a(16, "The Shootist", "O atirador", Silver, 40, false, t("Win gold in every shooting range challenge.", "Ganhe ouro em todos os desafios do estande de tiro.", "Gana el oro en todos los desafíos de la galería de tiro.")),
    a(17, "Top Fun", "Top Fun", Bronze, 15, false, t("Win a drone race at every Top Fun.", "Vença uma corrida de drones em cada Top Fun.", "Gana una carrera de drones en cada Top Fun.")),
    a(18, "Earn Cash, Not Kudos", "Sempre no corre", Bronze, 20, false, t("Win 20 different races.", "Vença 20 corridas diferentes.", "Gana 20 carreras distintas.")),
    a(19, "Baited My Tackle", "Pega na minha vara", Bronze, 10, false, t("Beat Cal at fishing.", "Vença o Cal na pescaria.", "Gana a Cal pescando.")),
    a(20, "Stick Fiddler", "Meia-lua e soco", Bronze, 10, false, t("Finish an arcade game.", "Zere um jogo de fliperama.", "Termina un juego de arcade.")),
    a(21, "Road to Rehabilitation", "Rumo à reabilitação", Bronze, 15, true, t("Finish Andy's last mission.", "Termine a última missão do Andy.", "Termina la última misión de Andy.")),
    a(22, "This Was No Boat Accident", "Não foi acidente de barco", Bronze, 15, true, t("Finish Kenton's last mission.", "Termine a última missão do Kenton.", "Termina la última misión de Kenton.")),
    a(23, "The Lone Rider", "Estrada solitária", Bronze, 15, true, t("Finish Billy's last mission.", "Termine a última missão do Billy.", "Termina la última misión de Billy.")),
    a(24, "Strangers & Freaks", "Estranhos e doidos", Silver, 30, false, t("Finish eight strangers' stories.", "Termine as histórias de oito estranhos.", "Termina las historias de ocho desconocidos.")),
    a(25, "Supply & Demand", "Oferta e procura", Bronze, 20, true, t("Finish Randy's last mission.", "Termine a última missão do Randy.", "Termina la última misión de Randy.")),
    a(26, "Spin On This!", "Spin On This!", Bronze, 15, true, t("Finish Tyrone's last mission.", "Termine a última missão do Tyrone.", "Termina la última misión de Tyrone.")),
    a(27, "Positive Mental Attitude", "Pensamentos positivos", Bronze, 10, false, t("Meditate at every spot in Leonida.", "Medite em todos os pontos de Leonida.", "Medita en todos los puntos de Leonida.")),
    a(28, "Fair Game", "Presa fácil", Bronze, 15, true, t("Hunt the rare animal Bret is after.", "Cace o animal raro que o Bret procura.", "Caza el animal raro que busca Bret.")),
    a(29, "Don't Touch My Deck", "Não toca no meu baralho", Silver, 30, false, t("Complete three sets of collectible cards.", "Complete três coleções de cartas.", "Completa tres colecciones de cartas.")),
    a(30, "You WAiNKer!", "Só no WAiNK", Silver, 30, false, t("Use WAiNK at 100 places.", "Use o WAiNK em 100 lugares.", "Usa WAiNK en 100 lugares.")),
    a(31, "One Last Thing", "Só mais uma coisa", Bronze, 5, false, t("Complete 50 challenges.", "Complete 50 desafios.", "Completa 50 desafíos.")),
    a(32, "Hot Together", "Pressão a dois", Bronze, 20, false, t("Shake off four stars with your partner.", "Despiste quatro estrelas junto com o parceiro.", "Despista cuatro estrellas junto a tu pareja.")),
    a(33, "Retail Therapy", "Banho de loja", Bronze, 20, false, t("Rob three stores in a row, no extra stars.", "Roube três lojas seguidas sem ganhar estrelas.", "Roba tres tiendas seguidas sin más estrellas.")),
    a(34, "Whip It Good", "Autos achados", Bronze, 20, false, t("Discover 100 vehicles.", "Descubra 100 veículos.", "Descubre 100 vehículos.")),
    a(35, "Gunslinger", "Pontaria focada", Bronze, 10, false, t("Take down five enemies in one Combat Focus.", "Derrube cinco inimigos em um só Foco de Combate.", "Derriba a cinco enemigos en un solo Combat Focus.")),
    a(36, "Catch Me If You Can", "Prenda-me se for capaz", Bronze, 10, true, t("Take off from the airport without leave.", "Decole do aeroporto sem autorização.", "Despega del aeropuerto sin permiso.")),
    a(37, "Challenging Tank", "Tanquinho invejável", Bronze, 10, true, UNKNOWN),
    a(38, "Sneakthief", "Mão leve", Bronze, 10, false, t("Rob a jewelry store unseen.", "Roube uma joalheria sem ser visto.", "Roba una joyería sin que te vean.")),
    a(39, "Maximum Withdrawal", "Sacou, vazou", Silver, 40, false, t("Empty five bank vaults and get away.", "Esvazie cinco cofres de banco e fuja.", "Vacía cinco cámaras de banco y escapa.")),
    a(40, "A Classic Blitz Play", "Jogada ensaiada clássica", Bronze, 10, false, t("Hit an armored truck and get away.", "Assalte um carro-forte e fuja.", "Asalta un furgón blindado y escapa.")),
    a(41, "The Goodtime State", "O Estado da Curtição", Bronze, 20, false, t("Visit every corner of Leonida.", "Visite cada canto de Leonida.", "Visita cada rincón de Leonida.")),
    a(42, "Pest Control", "Fazendo a limpa", Bronze, 20, false, t("Raid a hideout of every gang.", "Invada um esconderijo de cada gangue.", "Asalta un escondite de cada banda.")),
    a(43, "In The Beginning...", "No início…", Bronze, 5, true, t("Have a drink looking over Ocean Beach.", "Tome um drinque olhando Ocean Beach.", "Tómate algo mirando Ocean Beach.")),
    a(44, "Capital Offense", "Infração capital", Bronze, 5, true, t("Leave a showroom through the glass.", "Saia de uma concessionária pela vitrine.", "Sal de un concesionario por el cristal.")),
    a(45, "Let's Go Bowling", "Bora pro boliche", Bronze, 5, true, t("Bowl at Kolt & Associates.", "Jogue boliche na Kolt & Associates.", "Juega a los bolos en Kolt & Associates.")),
    a(46, "Personal Best", "Recorde pessoal", Bronze, 5, true, UNKNOWN),
    a(47, "Actions Speak Louder", "Melhor fazer do que falar", Bronze, 5, true, UNKNOWN),
    a(48, "Bad Luck, I Guess", "Azar, eu acho", Bronze, 5, true, UNKNOWN),
    a(49, "The Truth Is Out There", "A verdade está lá fora", Bronze, 5, true, UNKNOWN),
    a(50, "Ten Pin", "Strike", Bronze, 5, true, UNKNOWN),
    a(51, "Dime on the Dollar", "Lavou, tá novo", Bronze, 20, false, t("Launder $250,000 of marked bills.", "Lave US$ 250.000 em notas marcadas.", "Blanquea 250.000 $ en billetes marcados.")),
    a(52, "Treat Yo Self", "Eu mereço", Bronze, 15, false, t("Spend $100,000 in shops.", "Gaste US$ 100.000 em lojas.", "Gasta 100.000 $ en tiendas.")),
    a(53, "Little Boxes", "Tudo reservado", Bronze, 15, false, t("Own every garage.", "Compre todas as garagens.", "Compra todos los garajes.")),
    a(54, "On the Spot", "Tá na mão", Bronze, 15, false, t("Register ten vehicles in the Scooter Bros app.", "Registre dez veículos no app da Scooter Bros.", "Registra diez vehículos en la app de Scooter Bros.")),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_list_is_the_whole_set() {
        assert_eq!(LIST.len(), 55);
        assert_eq!(LIST.iter().map(|a| u32::from(a.points)).sum::<u32>(), 1000);
        let mut ids: Vec<u32> = LIST.iter().map(|a| a.id).collect();
        ids.sort_unstable();
        assert_eq!(ids, (1..=55).collect::<Vec<_>>(), "a number each, none twice");
        let of = |g| LIST.iter().filter(|a| a.grade == g).count();
        assert_eq!([of(Platinum), of(Gold), of(Silver), of(Bronze)], [1, 2, 6, 46]);
        assert_eq!(LIST.iter().filter(|a| a.secret).count(), 28);
    }

    #[test]
    fn a_language_without_texts_shows_the_english_one() {
        let first = by_id(1).unwrap();
        assert_eq!(first.about.of("pt-BR"), first.about.pt);
        assert_eq!(first.about.of("de"), first.about.en);
        assert_eq!(first.about.of(""), first.about.en);
        assert!(by_id(56).is_none());
        assert_eq!((first.name_in("pt-BR"), first.name_in("PT"), first.name_in("es"), first.name_in("")), ("Vivendo no paraíso", "Vivendo no paraíso", "Just Like Paradise", "Just Like Paradise"));
    }
}

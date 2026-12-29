//! Word lists for telling the languages apart.

/// Clearly English. Words that also exist in German (in, an, was, die, war, so, also, man, hat, am, will, bald, on) are left out on purpose.
pub(super) const EN: &str = "\
    the and is are you your yours with for this that these those please have has had not of to my \
    me we our us they them their he she his her it its be been being do does did done can could \
    should would must may might shall if then than when where which who why how what whose there \
    here from by at as or but because while until after before about into over under again only \
    just very more most much many any some no yes all each every both other another such same own \
    too now today tomorrow yesterday next last first new old good better best bad great thank \
    thanks hello hi dear sorry welcome access denied found failed failure missing invalid valid \
    unknown unable cannot expired required allowed forbidden unauthorized successful successfully \
    success warning error errors file files folder password name number date time day days week \
    month year customer customers order orders contract invoice payment delivery shipped sent send \
    received get got give take make made see show open closed close click press enter exit try \
    tried wait start started stop stopped run running save saved delete deleted remove removed add \
    added create created change changed update updated sign signed connect connected connection \
    check review attached following below above between within without during through out up down \
    off back way work works working need needs needed want use used using help know think look like \
    let keep call called read write written answer question message messages people company office \
    meeting morning evening afternoon night happy inform possible soon later early late already \
    still never always often sometimes nothing something anything everything someone anyone \
    everyone however therefore although though regarding regards sincerely quick high low big small \
    long short full empty right wrong true false one two three four five six seven eight nine ten";

/// Common in both languages, so they say nothing about the language.
pub(super) const BOTH: &str = "\
    update updated meeting name service server login password team access error file date customer \
    review time day open start stop test warm hand bank arm land all so rest art gut fast bad \
    number message connection order work back show one status transport system international \
    information high down office call check invoice see hut mutter ok okay";

/// Clearly German.
pub(super) const DE: &str = "\
    der die das und ist sind du ich mit für nicht ein eine einen einem einer eines bitte den dem \
    des zu zum zur von vom auf im am wir ihr sie er es uns euch mein meine dein deine sein seine \
    ihre kein keine auch aber oder weil dass wenn dann noch schon sehr mehr nur wie wo wer wann \
    warum hier dort heute morgen gestern bei nach vor über unter aus durch gegen ohne um bis seit \
    als habe hast hat haben hatte war waren wird werden wurde worden kann kannst können soll sollen \
    muss müssen möchte mag darf gibt geht steht lautet heißt sagt ja nein danke alle alles jetzt \
    immer wieder neue neuen neuer neues sich man was so da mal doch also wohl sowie bzw beim ins \
    ans denn ob damit dazu davon diese dieser dieses jede jeder jedes drei vier fünf sechs sieben \
    acht neun zehn eins zwei erste zweite offen fehler meldung datei kunde rechnung auftrag betreff";

/// French.
pub(super) const FR: &str = "\
    le la les un une des du de au aux et est sont ce cet cette ces je tu il elle nous vous ils \
    elles on me te se mon ma mes ton ta tes son sa ses notre nos votre vos leur leurs qui que \
    quoi dont où quand comment pourquoi quel quelle quels quelles ne pas plus moins très trop \
    peu beaucoup aussi encore déjà toujours jamais avec sans pour par sur sous dans en chez \
    entre vers avant après depuis pendant mais ou donc car si oui non merci bonjour bonsoir \
    salut voici voilà madame monsieur être avoir été était étaient sera seront avez avons ont \
    suis êtes sommes fait faire faut peut peux pouvez pouvons veux veut voulez voudrais doit \
    dois devez devons veuillez va vais vas allez aller vient tout tous toute toutes rien quelque \
    quelques chaque autre autres même mêmes nouveau nouvelle nouveaux nouvelles demain hier \
    matin soir semaine mois année jour jours heure heures minutes premier première dernier \
    dernière prochain prochaine deux trois quatre cinq six sept huit neuf dix lundi mardi \
    mercredi jeudi vendredi samedi dimanche janvier février mars avril mai juin juillet août \
    septembre octobre novembre décembre facture commande livraison réunion dossier fichier \
    erreur client cliente clients société entreprise équipe projet tâche tâches rendez rappel \
    courriel envoyer envoyé ajouter ajouté supprimer supprimé reçu ouvert ouverte ouvertes fermé \
    retard euros à a y là ici alors ainsi puis bien bon bonne lui eux celui celle ceux afin \
    lorsque parce comme selon";

/// Italian.
pub(super) const IT: &str = "\
    il lo la i gli le un uno una di del dello della dei degli delle a al allo alla ai agli alle \
    da dal dallo dalla dai dagli dalle in nel nello nella nei negli nelle su sul sullo sulla sui \
    sugli sulle con per tra fra e ed o è sono sei siamo siete era erano sarà saranno essere \
    stato stata stati state io tu lui lei noi voi loro mi ti ci vi si ne mio mia miei mie tuo \
    tua suo sua suoi sue nostro nostra nostri vostro vostra che chi cui cosa quale quali quando \
    come dove perché quanto quanti non più meno molto molti poco troppo anche ancora già sempre \
    mai senza dopo prima durante entro verso ma se sì no grazie buongiorno buonasera ciao ecco \
    signora signor signore ho hai ha abbiamo avete hanno avere fatto fare fa può puoi possiamo \
    potete posso vuoi vuole vorrei volete deve devi devo dobbiamo bisogna va vado viene tutto \
    tutti tutta tutte niente nulla qualche ogni altro altra altri altre stesso stessa nuovo \
    nuova nuovi nuove domani ieri oggi mattina sera pomeriggio settimana mese mesi anno giorno \
    giorni ora ore minuti primo ultimo ultima prossimo prossima due tre quattro cinque sette \
    otto nove dieci lunedì martedì mercoledì giovedì venerdì sabato domenica gennaio febbraio \
    marzo aprile maggio giugno luglio agosto settembre ottobre novembre dicembre fattura fatture \
    ordine ordini consegna riunione file errore cliente clienti azienda squadra progetto \
    attività appuntamento promemoria inviare inviato aggiungere aggiunto eliminare ricevuto \
    aperto aperta aperti aperte chiuso ritardo scaduto scaduta euro questo questa questi queste \
    quello quella quelli qui qua così poi allora bene buono quindi oppure però adesso favore";

/// In several languages, so they do not decide between German, French and Italian.
pub(super) const SHARED: &str = "\
    de in per a al me no i die on un est an do so com via pro plus tour non si la le con chef mars \
    mai six tu ton car pour minutes client clients file one come state sue sole y te son nove \
    prima era novembre altro solo pas dai euro euros da du es e o";

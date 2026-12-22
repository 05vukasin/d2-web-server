/* "2027-04-17T09:00" -> "SUB 17.04.2027 · 09:00"; the weekday follows from the calendar date alone */
const DAYS=['NED','PON','UTO','SRE','ČET','PET','SUB'];
const when=l=>{const [y,m,d]=l.slice(0,10).split('-');return `${DAYS[new Date(Date.UTC(y,m-1,d)).getUTCDay()]} ${d}.${m}.${y} · ${l.slice(11)}`};
/* the API answers with codes; this is their text for the visitor */
const ERR={bad_race:'Izaberi trku.',bad_shirt:'Izaberi veličinu majice.',bad_jmbg:'JMBG nije ispravan.',bad_email:'E-mail adresa nije ispravna.',
  not_verified:'Ime, prezime i JMBG se ne slažu sa bazom građana.',closed:'Prijave za ovu trku su zatvorene.',
  full:'Nema više slobodnih mesta.',day_taken:'Već imaš prijavu za taj dan.',storage:'Greška pri čuvanju. Pokušaj ponovo.',rate_limited:'Previše zahteva. Sačekaj malo pa probaj ponovo.',
  bad_code:'Prijava nije pronađena ili kod nije ispravan.',cancel_closed:'Otkazivanje je moguće najkasnije 48 h pre starta.',
  bad_username:'Korisničko ime: 3–20 malih slova, cifara ili _.',bad_password:'Lozinka mora imati najmanje 8 znakova.',
  username_taken:'Korisničko ime je zauzeto.',jmbg_taken:'Za ovaj JMBG već postoji nalog.',bad_login:'Pogrešno korisničko ime ili lozinka.',
  no_session:'Prijavi se ponovo.',accounts_full:'Trenutno nije moguće otvoriti nalog.',
  no_registration:'Prijava nije pronađena.',edit_closed:'Izmena je moguća najkasnije 48 h pre starta.',bad_package:'Izaberi startni paket.'};
/* no answer at all: a form ends it with a full stop, the status line on the first screen does not */
const OFFLINE='Nema veze sa serverom';
const errText=code=>ERR[code]||'Nešto nije u redu. Pokušaj ponovo.';
const norm=s=>s.toLowerCase().replace(/đ/g,'dj').normalize('NFD').replace(/[\u0300-\u036f]/g,'');
const esc=s=>s.replace(/[&<>"']/g,c=>`&#${c.charCodeAt(0)};`);

//##########################################################
//#####################   WEB PART   #######################
//##########################################################

use matchbox_socket::WebRtcSocket;
use futures::{select,FutureExt,StreamExt};

#[derive(Debug,Clone,Serialize,Deserialize)]
enum MessageContent {
    Insert(Item),
    Delete(Id),
    Msg(String)
}

#[derive(Debug,Clone,Serialize,Deserialize)]
struct Message {
    sender : String,
    receiver : String,
    content : MessageContent
}

enum ActionToDo{
    Quit,
    Insert(char),
    Delete,
    Right,
    Left,
    Nothing
}

fn manage_key(event_read : Event, cursor_index : usize, current_len : usize)  -> ActionToDo{
    use ActionToDo::{Quit,Insert,Delete,Right,Left,Nothing};

    if let Event::Key(key_event) = event_read{
        match key_event.code {
                // QUITTER (Echap ou Ctrl+C)
                KeyCode::Esc => {return Quit}
                KeyCode::Char('c') if key_event.modifiers.contains(KeyModifiers::CONTROL) => {return Quit}

                // EFFACER (Backspace)
                KeyCode::Backspace => {
                    if cursor_index > 0 {
                        // On supprime l'élément PRÉCÉDENT le curseur
                        return Delete;
                    }
                    return Nothing;
                }

                // DÉPLACEMENT CURSEUR (Gauche)
                KeyCode::Left => {
                    if cursor_index > 0 {
                        return Left;
                    }
                    return Nothing;
                }

                // DÉPLACEMENT CURSEUR (Droite)
                KeyCode::Right => {
                    if cursor_index < current_len {
                        return Right;
                    }
                    return Nothing;
                }

                // RETOUR A LA LIGNE
                KeyCode::Enter => {
                    return Insert('\n');
                }

                // INSÉRER (N'importe quel caractère)
                KeyCode::Char(c) => {
                    return Insert(c);
                }

                _ => {return Nothing;}
            }
        }
    Nothing
}

fn display(chars : &[char],mut cursor_index : usize,stdout : &mut Stdout){
    let current_len = chars.len();


    // On s'assure que le curseur ne dépasse pas
    if cursor_index > current_len {
        cursor_index = current_len;
    }

    // On nettoie l'écran et on se place en haut à gauche
    stdout.execute(Clear(ClearType::All)).unwrap();
    stdout.execute(MoveTo(0, 0)).unwrap();

    stdout.execute(Print("--- DÉMO FUGUE CRDT (Temps Réel) ---\r\n")).unwrap();
    stdout.execute(Print("Commandes : Écrivez, 'Backspace' pour effacer, 'Esc' pour quitter.\r\n")).unwrap();
    stdout.execute(Print("---------------------------------------\r\n")).unwrap();

    // Construction de la ligne avec le curseur visuel
    // On reconstruit une String pour l'affichage en insérant le curseur '|'
    let mut display_str = String::new();
    for (i, c) in chars.iter().enumerate() {
        if i == cursor_index {
            display_str.push('|'); // Curseur visuel
        }
        if *c == '\n'{
            display_str.push_str("\r\n");
        }
        else{
            display_str.push(*c);
        }
    }
    // Si le curseur est à la toute fin
    if cursor_index == current_len {
        display_str.push('|');
    }

    stdout.execute(Print(format!("Contenu : {}\r\n", display_str))).unwrap();
    stdout.execute(Print(format!("Index Logique : {}\r\n", cursor_index))).unwrap();
}

struct CleanUp;

impl Drop for CleanUp {
    fn drop(&mut self) {
        // Ce code s'exécute TOUJOURS à la fin, même après un panic!
        let _ = disable_raw_mode(); // On ignore l'erreur si ça échoue
        println!("\r\n🧹 Terminal nettoyé. Au revoir !");
    }
}

#[tokio::main]
async fn main(){
    // To avoid a crash from the terminal if the program crashes
    let _guard = CleanUp;
    

    let (mut socket,loop_fut) = WebRtcSocket::new_reliable("ws://localhost:3536/room_a");
    let mut channel = socket.take_channel(0).unwrap();

    println!("Connexion au réseau P2P en cours...");

    let loop_fut = loop_fut.fuse();
    tokio::spawn(async move {
        //manage matchbox discussion
        let _  = loop_fut.await;
    });

    println!("connectés! ");
    let mut doc = DocumentTree::create_new_doc(String::from("a"));
    let mut id_counter = 0;
    let mut cursor_index = 0;
    let agent = String::from("mon agent");

    let config_bincode = bincode::config::standard();
    enable_raw_mode().unwrap();
    let mut change : bool;
    let mut stdout = stdout();
    loop {
        change = false;
        let peers: Vec<_> = socket.connected_peers().collect();
        if event::poll(Duration::from_millis(10)).unwrap(){
            let event_read = event::read().unwrap();
            match manage_key(event_read,cursor_index,doc.get_len()){
                ActionToDo::Insert(c) => {
                    let item_to_insert = doc.insert(cursor_index, c, Id::Common{agent:agent.clone(),counter : id_counter});
                    cursor_index+=1;
                    id_counter +=1;
                    change = true;
                    
                    let packet = bincode::serde::encode_to_vec(&MessageContent::Insert(item_to_insert),config_bincode).unwrap();

                    for peer in peers{
                        channel.send(packet.clone().into(),peer);
                    }
                }

                ActionToDo::Delete => {
                    //we delete the character before the cursor
                    let delete_result = doc.delete(cursor_index-1);

                    if let Some(id_to_delete) = delete_result{
                        cursor_index -=1;
                        change = true;

                        let packet = bincode::serde::encode_to_vec(&MessageContent::Delete(id_to_delete),config_bincode).unwrap();

                        for peer in peers{
                            channel.send(packet.clone().into(),peer);
                        }
                    }
                }

                ActionToDo::Right => {
                    cursor_index += 1;
                    change = true;
                }

                ActionToDo::Left => {
                    cursor_index -= 1;
                    change = true;
                }
                ActionToDo::Quit => {
                    break;
                }
                ActionToDo::Nothing => {}
            }
        }

        for (_,packet) in channel.receive(){
            if let Ok((msg,length)) = bincode::serde::decode_from_slice::<MessageContent,_>(&packet, config_bincode){
                match msg {
                    MessageContent::Insert(item) => {
                        match doc.insert_instruction(item){
                            InsertInstructionResult::InsertAt(insert_index) => {
                                change = true;
                                if insert_index <= cursor_index{
                                    cursor_index +=1;
                                }
                            }
                            // Faire les cas origin left et right manquants
                            _ => {}
                        }
                    }
                    MessageContent::Delete(id) => {
                        match doc.delete_instruction(id){
                            DeleteInstructionResult::DeletedAt(delete_index) => {
                                change = true;
                                if delete_index < cursor_index && cursor_index > 0{
                                    cursor_index -= 1;
                                }
                            }
                            // faire le cas Not found avec le systeme de queue
                            _ => {}
                            
                        }
                    }
                    MessageContent::Msg(s) => {
                        panic!("Unknown message received: {}",s);
                    }
                }
            }
            else{
                panic!("Unknown communication message received")
            };
        }

        for (peer, state) in socket.update_peers() {
            match state {
                matchbox_socket::PeerState::Connected => {
                    println!("🟢 CONNECTÉ avec {:?}", peer);
                }
                matchbox_socket::PeerState::Disconnected => {
                    println!("🔴 DÉCONNECTÉ de {:?}", peer);
                }
            }
        }

        if change{
            display(doc.get_char_content(), cursor_index, &mut stdout);
        }
    }
}
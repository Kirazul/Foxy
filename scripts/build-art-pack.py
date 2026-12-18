"""Builds crates/foxy-hands/assets/art.pack: Foxy's library of flat illustrations for drawing scenes.

Sources (both permissive; their notices are kept in crates/foxy-hands/assets/ART-NOTICE.txt):
- Microsoft Fluent Emoji, "Flat" style (MIT): https://github.com/microsoft/fluentui-emoji
- Unicode CLDR emoji annotations (Unicode License v3): https://github.com/unicode-org/cldr-json
  (names and keywords in English, French, German, Spanish and Arabic)

Usage (paths to local checkouts):
    python scripts/build-art-pack.py <fluentui-emoji dir> <cldr annotations dir with en.json, fr.json...>

The pack is zlib-compressed UTF-8 text, two lines per picture:
    @key|kind|size|en names,...|fr ...|de ...|es ...|ar ...
    <viewBox w> <viewBox h>|<the SVG's inner elements>
kind: g stands on the ground, s floats in the sky, w sits on water, i an item (centred when alone).
size: default height in percent of the canvas height.
"""

import json
import os
import re
import sys
import zlib

# Folder name : kind : size. Kind and size default by group below.
PICK = """
House:g:42 House with garden:g:42 Houses:g:40 Hut:g:34 Castle:g:55 Church:g:50 Mosque:g:50 School:g:42 Hospital:g:45
Office building:g:55 Factory:g:42 Bank:g:42 Hotel:g:50 Stadium:g:35 Tent:g:28 Camping:g:35 Circus tent:g:40
Ferris wheel:g:50 Roller coaster:g:40 Fountain:g:30 Statue of liberty:g:55 Classical building:g:42 Department store:g:45
Post office:g:42 Convenience store:g:40 Derelict house:g:40 Building construction:g:45 Cityscape:g:55 Brick:g:8
Mountain:g:60 Snow-capped mountain:g:60 Mount fuji:g:55 Volcano:g:55 Desert island:g:40 Desert:g:40 National park:g:40
Rock:g:12 Wood:g:10 Water wave:w:20 Sunrise:i:40 Sunrise over mountains:i:40
Sun:s:24 Sun with face:s:24 Sun behind cloud:s:24 Sun behind small cloud:s:24 Cloud:s:16 Cloud with rain:s:20
Cloud with lightning:s:20 Cloud with snow:s:20 Cloud with lightning and rain:s:20 Rainbow:s:32 Crescent moon:s:18
Full moon:s:18 Full moon face:s:18 Star:s:8 Glowing star:s:9 Shooting star:s:12 Comet:s:14 Ringed planet:s:16
Snowflake:s:8 Droplet:s:6 Tornado:g:40 Fire:g:16 High voltage:s:14 Umbrella:g:22 Umbrella on ground:g:22
Airplane:s:14 Small airplane:s:12 Helicopter:s:14 Rocket:s:30 Flying saucer:s:16 Satellite:s:14 Parachute:s:20
Automobile:g:20 Taxi:g:20 Police car:g:20 Racing car:g:16 Sport utility vehicle:g:22 Pickup truck:g:20
Delivery truck:g:24 Fire engine:g:24 Ambulance:g:24 Bus:g:26 Tractor:g:22 Bicycle:g:16 Motorcycle:g:18
Kick scooter:g:16 Skateboard:g:6 Locomotive:g:26 Train:g:22 Tram:g:26 Sailboat:w:30 Motor boat:w:18 Speedboat:w:16
Passenger ship:w:28 Ship:w:30 Canoe:w:10 Anchor:i:20 Fuel pump:g:24 Stop sign:g:26 Vertical traffic light:g:30
Construction:g:16 Wheel:i:20 Alarm clock:i:30 Watch:i:30 Mantelpiece clock:i:30 Hourglass done:i:30 Snowman:g:30
Christmas tree:g:45 Jack-o-lantern:g:16 Fireworks:s:30 Sparkler:i:20 Sparkles:s:12 Balloon:s:18 Kite:s:16
Party popper:i:30 Confetti ball:s:16 Wrapped gift:g:16 Teddy bear:g:18 Trophy:i:35 1st place medal:i:30 Soccer ball:g:8
Basketball:g:8 American football:g:8 Baseball:g:6 Tennis:g:6 Volleyball:g:8 Bowling:g:12 Game die:i:25 Video game:i:25
Joystick:i:25 Crystal ball:i:30 Artist palette:i:30 Framed picture:i:35 Puzzle piece:i:25 Chess pawn:i:25 Magic wand:i:30
Ribbon:i:25 Ticket:i:25 Skis:g:20 Ice skate:g:12 Pool 8 ball:g:8 Flying disc:s:8
Deciduous tree:g:46 Evergreen tree:g:48 Palm tree:g:50 Cactus:g:26 Sunflower:g:22 Tulip:g:12 Rose:g:12 Hibiscus:g:10
Blossom:g:10 Cherry blossom:g:10 White flower:g:10 Bouquet:g:20 Potted plant:g:18 Seedling:g:8 Herb:g:8 Four leaf clover:g:8
Maple leaf:s:8 Fallen leaf:g:8 Lotus:w:12 Mushroom:g:10 Wilted flower:g:12 Sheaf of rice:g:20 Shamrock:g:8 Feather:s:10
Cat:g:16 Black cat:g:16 Dog:g:18 Poodle:g:18 Guide dog:g:18 Fox:g:16 Wolf:g:20 Lion:g:24 Tiger:g:24 Leopard:g:22
Horse:g:30 Unicorn:g:30 Zebra:g:28 Cow:g:26 Ox:g:26 Pig:g:18 Ram:g:18 Ewe:g:18 Goat:g:20 Llama:g:28 Camel:g:32
Two-hump camel:g:32 Elephant:g:34 Giraffe:g:48 Hippopotamus:g:26 Rhinoceros:g:26 Kangaroo:g:28 Deer:g:28 Moose:g:30
Bison:g:28 Bear:g:26 Polar bear:g:26 Panda:g:24 Koala:g:18 Monkey:g:20 Gorilla:g:28 Orangutan:g:26 Sloth:g:18
Rabbit:g:14 Mouse:g:8 Rat:g:8 Hamster:g:8 Chipmunk:g:10 Hedgehog:g:10 Raccoon:g:14 Badger:g:14 Skunk:g:14 Otter:g:14
Beaver:g:14 Bat:s:12 Bird:s:10 Dove:s:10 Eagle:s:16 Owl:g:16 Parrot:g:16 Peacock:g:26 Flamingo:g:28 Swan:w:18
Duck:w:12 Chicken:g:14 Rooster:g:16 Baby chick:g:8 Penguin:g:20 Turkey:g:18 Dodo:g:18 Phoenix bird:s:24
Frog:g:10 Turtle:g:12 Snake:g:14 Lizard:g:10 Crocodile:g:16 T-rex:g:40 Sauropod:g:45 Dragon:s:30 Mammoth:g:36
Fish:w:12 Tropical fish:w:12 Blowfish:w:12 Dolphin:w:20 Whale:w:24 Spouting whale:w:26 Shark:w:22 Octopus:w:16
Jellyfish:w:14 Crab:g:8 Lobster:w:12 Seal:w:16 Spiral shell:g:8 Coral:w:16 Snail:g:8 Butterfly:s:10 Honeybee:s:8
Lady beetle:g:6 Ant:g:5 Spider:g:8 Spider web:s:30 Worm:g:6 Microbe:i:30 Paw prints:g:8 Nest with eggs:g:12
Person standing:g:34 Person walking:g:34 Person running:g:34 Man standing:g:36 Woman standing:g:34 Man walking:g:36
Woman walking:g:34 Man running:g:36 Woman running:g:34 Boy:i:30 Girl:i:30 Baby:i:24 Child:i:30 Man:i:34 Woman:i:34
Person:i:34 Old man:i:34 Old woman:i:34 Person biking:g:30 Person swimming:w:16 Person surfing:w:30 Skier:g:32
Snowboarder:g:32 Person climbing:g:34 Person in lotus position:g:28 Person juggling:g:34 People hugging:g:34 Santa claus:i:34
Mrs claus:i:34 Princess:i:34 Prince:i:34 Astronaut:i:34 Firefighter:i:34 Police officer:i:34 Cook:i:34 Farmer:i:34
Teacher:i:34 Student:i:34 Artist:i:34 Scientist:i:34 Health worker:i:34 Pilot:i:34 Detective:i:34 Ninja:i:34
Person superhero:g:36 Person mage:g:36 Person fairy:s:24 Person genie:s:30 Person merpeople:w:30 Person vampire:g:36
Person zombie:g:36 Person elf:g:34 Troll:g:36 Waving hand:i:30 Thumbs up:i:30 Clapping hands:i:30 Footprints:g:10
Red apple:i:30 Green apple:i:30 Banana:i:30 Grapes:i:30 Strawberry:i:28 Cherries:i:28 Peach:i:28 Pear:i:30
Pineapple:i:36 Watermelon:i:30 Melon:i:30 Lemon:i:28 Tangerine:i:28 Mango:i:30 Coconut:i:30 Kiwi fruit:i:28
Avocado:i:30 Tomato:i:28 Carrot:i:30 Ear of corn:i:30 Broccoli:i:30 Eggplant:i:30 Potato:i:28 Hot pepper:i:30
Bell pepper:i:28 Cucumber:i:30 Garlic:i:26 Onion:i:26 Bread:i:28 Croissant:i:28 Baguette bread:i:30 Cheese wedge:i:28
Egg:i:24 Pancakes:i:30 Waffle:i:28 Hamburger:i:32 French fries:i:32 Pizza:i:32 Hot dog:i:30 Sandwich:i:30 Taco:i:28
Spaghetti:i:32 Sushi:i:26 Steaming bowl:i:30 Bowl with spoon:i:30 Popcorn:i:32 Birthday cake:i:40 Shortcake:i:30
Cupcake:i:30 Pie:i:28 Cookie:i:26 Doughnut:i:26 Chocolate bar:i:30 Candy:i:22 Lollipop:i:32 Ice cream:i:34
Soft ice cream:i:34 Honey pot:i:28 Hot beverage:i:28 Teapot:i:30 Teacup without handle:i:22 Glass of milk:i:30
Beer mug:i:30 Wine glass:i:32 Cocktail glass:i:32 Tropical drink:i:32 Baby bottle:i:30 Fork and knife with plate:i:30
Backpack:i:30 Basket:i:26 Bathtub:i:30 Bed:i:30 Bell:i:28 Books:i:28 Open book:i:28 Briefcase:i:28 Bucket:i:24
Calendar:i:30 Camera:i:28 Candle:i:32 Chair:i:32 Clipboard:i:32 Coin:i:24 Crown:i:26 Desktop computer:i:34 Laptop:i:30
Door:i:40 Window:i:36 Dress:i:34 T-shirt:i:30 Jeans:i:34 Top hat:i:26 Billed cap:i:22 Running shoe:i:22 Scarf:i:30
Gloves:i:26 Sunglasses:i:20 Glasses:i:20 Drum:i:28 Guitar:i:40 Violin:i:40 Trumpet:i:28 Saxophone:i:38 Accordion:i:30
Musical note:i:28 Musical notes:i:28 Microphone:i:34 Headphone:i:30 Radio:i:28 Television:i:30 Mobile phone:i:32
Telephone:i:26 Keyboard:i:20 Computer mouse:i:20 Printer:i:28 Light bulb:i:32 Flashlight:i:28 Key:i:24 Locked:i:30
Gear:i:30 Hammer:i:32 Wrench:i:32 Axe:i:32 Toolbox:i:28 Ladder:i:44 Scissors:i:30 Pencil:i:34 Paintbrush:i:34
Crayon:i:32 Magnifying glass tilted left:i:30 Telescope:i:36 Microscope:i:36 Envelope:i:24 Package:i:28 Newspaper:i:30
Money bag:i:30 Gem stone:i:24 Ring:i:24 Shopping cart:i:30 Shopping bags:i:30 Battery:i:30 Magnet:i:28 Shield:i:30
Lipstick:i:30 Couch and lamp:i:34 Toilet:i:32 Shower:i:34 Soap:i:22 Toothbrush:i:30 Broom:i:40 Bubbles:s:20
Red heart:s:16 Two hearts:s:16 Sparkling heart:s:16 Broken heart:s:16 Grinning face:i:30 Smiling face with heart-eyes:i:30
Face with tears of joy:i:30 Smiling face with sunglasses:i:30 Winking face:i:30 Partying face:i:30 Crying face:i:30
Angry face:i:30 Thinking face:i:30 Sleeping face:i:30 Star-struck:i:30 Ghost:s:24 Alien:i:30 Alien monster:i:30
Robot:i:30 Skull:i:30 Clown face:i:30 Pile of poo:g:16 Collision:s:20 Dizzy:s:14 Zzz:s:14 Speech balloon:s:20
Thought balloon:s:20 Hundred points:i:30 Check mark:i:30 Cross mark:i:30 Warning:i:30 Recycling symbol:i:30
Peace symbol:i:30 Yin yang:i:30 Red question mark:i:30 Infinity:i:24 Atom symbol:i:30 No entry:i:30
"""


def picks():
    out = []
    for m in re.finditer(r"([^:\n]+?):([gswi]):(\d+)", PICK):
        out.append((m.group(1).strip(), m.group(2), int(m.group(3))))
    return out


NUM = re.compile(r"-?(?:\d+\.\d*|\.\d+|\d+)(?:[eE][-+]?\d+)?")


def short(x):
    s = f"{round(float(x), 2):.2f}".rstrip("0").rstrip(".")
    if s.startswith("0."):
        s = s[1:]
    elif s.startswith("-0."):
        s = "-" + s[2:]
    return "0" if s in ("", "-0", "-") else s


def minify_d(d):
    if re.search(r"[aA]", d):
        return d  # arc flags may be packed: leave arcs untouched
    out = NUM.sub(lambda m: " " + short(m.group(0)), d)
    out = re.sub(r"\s+", " ", out)
    out = re.sub(r" ?([MLHVCSQTZmlhvcsqtz]) ?", r"\1", out)
    out = re.sub(r" -", "-", out)
    return out.strip()


def svg_file(folder):
    for sub in ("Flat", os.path.join("Default", "Flat")):
        d = os.path.join(folder, sub)
        if os.path.isdir(d):
            for f in sorted(os.listdir(d)):
                if f.endswith(".svg"):
                    return os.path.join(d, f)
    return None


def inner(svg):
    vb = re.search(r'viewBox="0 0 ([\d.]+) ([\d.]+)"', svg)
    w, h = (vb.group(1), vb.group(2)) if vb else ("32", "32")
    body = svg[svg.index(">", svg.index("<svg")) + 1 : svg.rindex("</svg>")]
    body = re.sub(r' d="([^"]*)"', lambda m: ' d="' + minify_d(m.group(1)) + '"', body)
    body = re.sub(r' clip-rule="[^"]*"', "", body)
    body = re.sub(r">\s+<", "><", body).strip()
    return w, h, body


def names(cldr, glyph, lang):
    out = []
    for table in cldr[lang]:
        a = table.get(glyph) or table.get(glyph.replace("️", ""))
        if a:
            out += a.get("tts", []) + a.get("default", [])[:4]
    seen = []
    for n in out:
        n = n.strip().lower().replace("|", " ").replace(",", " ")
        if n and n not in seen:
            seen.append(n)
    return ",".join(seen[:6])


def main():
    fluent, cldr_dir = sys.argv[1], sys.argv[2]
    langs = ["en", "fr", "de", "es", "ar"]
    cldr = {}
    for l in langs:
        tables = []
        for f in (f"{l}.json", f"{l}-derived.json"):
            p = os.path.join(cldr_dir, f)
            if os.path.exists(p):
                j = json.load(open(p, encoding="utf8"))
                tables.append(j.get("annotations", j.get("annotationsDerived", {})).get("annotations", {}))
        cldr[l] = tables
    lines = []
    missing = []
    raw = 0
    for folder, kind, size in picks():
        path = os.path.join(fluent, "assets", folder)
        f = svg_file(path)
        if not f:
            missing.append(folder)
            continue
        meta = json.load(open(os.path.join(path, "metadata.json"), encoding="utf8"))
        svg = open(f, encoding="utf8").read()
        raw += len(svg.encode())
        w, h, body = inner(svg)
        key = folder.lower().replace(" ", "-")
        ns = [folder.lower() + "," + names(cldr, meta["glyph"], "en")] + [names(cldr, meta["glyph"], l) for l in langs[1:]]
        ns = [",".join(dict.fromkeys(x.split(","))).strip(",") for x in ns]
        lines.append(f"@{key}|{kind}|{size}|" + "|".join(ns))
        lines.append(f"{w} {h}|{body}")
    text = "\n".join(lines) + "\n"
    packed = zlib.compress(text.encode(), 9)
    out = os.path.join(os.path.dirname(__file__), "..", "crates", "foxy-hands", "assets", "art.pack")
    os.makedirs(os.path.dirname(out), exist_ok=True)
    open(out, "wb").write(packed)
    print(f"{len(lines) // 2} pictures, sources {raw} bytes, text {len(text)} bytes, packed {len(packed)} bytes")
    if missing:
        print("missing:", ", ".join(missing))


if __name__ == "__main__":
    main()

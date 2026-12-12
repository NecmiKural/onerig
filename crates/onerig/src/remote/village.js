"use strict";

// The landscape is painted once per update. Transparent HTML buttons above
// the cottages keep keyboard focus and screen-reader labels out of the bitmap.
const ink = "#503e39", wood = "#a66441", straw = "#ffdc91";

function paintVillage(canvas, plots) {
  const painter = new VillagePainter(canvas.getContext("2d"));
  painter.paint(plots);
}

class VillagePainter {
  constructor(ctx) {
    this.ctx = ctx;
    this.seed = 41;
  }

  rand(n) {
    this.seed = (this.seed * 16807) % 2147483647;
    return Math.floor(this.seed / 2147483647 * n);
  }

  rect(x, y, w, h, color) {
    this.ctx.fillStyle = color;
    this.ctx.fillRect(Math.round(x), Math.round(y), w, h);
  }

  oval(x, y, rx, ry, color) {
    for (let i = -ry; i <= ry; i++) {
      const width = Math.floor(rx * Math.sqrt(1 - i * i / (ry * ry)));
      this.rect(x - width, y + i, 2 * width + 1, 1, color);
    }
  }

  box(x, y, w, h, color, edge = ink) {
    this.rect(x, y, w, h, edge);
    this.rect(x + 2, y + 2, w - 4, h - 4, color);
  }

  pine(x, y, scale) {
    const s = scale;
    this.oval(x + 2, y, 8*s, 2*s, "#679359");
    this.rect(x - s, y - 6*s, 3*s, 6*s, "#634937");
    for (let tier = 0; tier < 3; tier++) {
      const base = y - (3 + tier*5)*s;
      for (let j = 0; j < 10; j++) {
        const w = Math.floor((10-j)*(0.84-tier*0.14))*s;
        this.rect(x-w, base-j*s, w*2+s, s, "#244f45");
        if (j > 0) this.rect(x-w, base-j*s, w+s, s, "#39805a");
        if (j > 2) this.rect(x-w, base-j*s, s + Math.floor(w/2), s, "#69a851");
      }
    }
  }

  fence(x,y,n) {
    for (const off of [-8,-4]) {
      this.rect(x, y+off, n*11, 3, "#865336");
      this.rect(x, y+off, n*11, 1, "#ffce83");
    }
    for (let i=0; i<=n; i++) {
      this.rect(x+i*11-2, y-11, 5, 12, "#815138");
      this.rect(x+i*11-1, y-11, 2, 10, "#edab5f");
      this.rect(x+i*11-1, y-12, 3, 2, straw);
    }
  }

  stream(y) {
    return Math.round(236 + 16*Math.sin(y/41) + 11*Math.cos(y/22));
  }

  meadow() {
    this.rect(0,0,480,300,"#a8cf68");
    for (let i=0; i<240; i++) this.oval(this.rand(480),this.rand(300),8+this.rand(27),2+this.rand(10),
      ["#a1c964","#b5d76e","#99c461"][this.rand(3)]);
    for (let i=0; i<1580; i++) {
      const x=this.rand(480), y=this.rand(300);
      this.rect(x,y,2+this.rand(3),1,this.rand(2) ? "#80b55b" : "#c6df7b");
      if (i%6===0) {
        this.rect(x+1,y-2,1,3,"#63954e");
        this.rect(x,y-3,3,2,["#fff3ad","#f89460","#fffdcf"][this.rand(3)]);
      }
    }
  }

  paths() {
    for (const x of [165,315]) {
      for (let y=85; y<250; y++) {
        const bend = x + Math.sin(y/25)*12;
        this.rect(bend-9,y,18+this.rand(3),1,"#d8ad66");
        this.rect(bend-7,y,14+this.rand(3),1,"#f6d48c");
      }
      for (const y of [105,232]) this.oval(x<240 ? 132:344,y,63,14,"#f5d08a");
    }
    for (let x=151;x<323;x++) {
      const y=144+Math.sin(x/20)*5;
      this.rect(x,y,1,23+this.rand(3),"#d4a865");
      this.rect(x,y+2,1,18+this.rand(3),"#f8d891");
      this.rect(x,y+this.rand(20),2,1,"#e7bb73");
    }
  }

  river() {
    for (let y=0;y<300;y++) {
      const x=this.stream(y);
      this.rect(x-27,y,54,1,"#629856");
      this.rect(x-24,y,48,1,"#976742");
      this.rect(x-22,y,44,1,"#f3cd80");
      this.rect(x-20,y,40,1,"#a3e5cb");
      this.rect(x-18,y,36,1,"#58c6ca");
      this.rect(x-13,y,26,1,"#40adbf");
      if (this.rand(4)===0) this.rect(x-16+this.rand(26),y,3+this.rand(7),1,"#a1ecdc");
    }
  }

  bridge() {
    const b=this.stream(151);
    for (let i=-5;i<=5;i++) {
      this.rect(b+6*i,142,6,26,ink);
      this.rect(b+6*i,143,5,23,i%2 ? "#d68d51" : "#eaa961");
      this.rect(b+6*i,144,1,19,"#f7c47a");
    }
    this.fence(b-30,144,6);
    this.fence(b-30,167,6);
  }

  forest() {
    for (let i=0;i<3;i++) {
      for (let x=this.rand(12);x<500;x+=12+this.rand(13)) {
        if (Math.abs(x-250)>33) this.pine(x,7+i*15+this.rand(8),2+this.rand(2));
      }
    }
    for (let y=30;y<340;y+=15) {
      this.pine(this.rand(32),y,2+this.rand(2));
      this.pine(450+this.rand(32),y,2+this.rand(2));
      if (y%3===0 && Math.abs(y-154)>38) this.pine(this.stream(y)-29-this.rand(5),y,1);
    }
    for (let x=0;x<490;x+=13+this.rand(10)) {
      if (Math.abs(x-251)>31) this.pine(x,313+this.rand(18),2+this.rand(2));
    }
  }

  paddocks() {
    for (const x of [48,386]) {
      this.fence(x,158,4);
      this.fence(x,277,4);
    }
  }

  garden(x,y) {
    this.fence(x-39,y-38,7);
    for (let row=0;row<4;row++) {
      const top=y-28+row*9;
      this.rect(x-34,top,68,8,"#a3653d");
      this.rect(x-34,top,68,2,"#cc8b48");
      for (let col=-30;col<=30;col+=10) {
        this.rect(x+col-2,top-2,5,7,"#427845");
        this.rect(x+col-4,top,9,3,"#669d3e");
        this.rect(x+col-2,top-2,4,4,row%2 ? "#f99034" : "#fae173");
      }
    }
  }

  cottage(x,y,index,awake) {
    const [dark,mid,light] = [
      ["#953e31","#d85a37","#ff9953"],["#34516a","#377b91","#66b6ba"],
      ["#674368","#945480","#d98799"],["#99562e","#db8a31","#ffd467"]
    ][index];
    this.oval(x+4,y+1,45,8,"#a78951");
    this.box(x-32,y-37,64,39,"#ecb86e");
    this.rect(x-29,y-30,56,25,"#ffe0a0");
    this.rect(x-30,y-34,60,8,"#c58951");
    for (const offset of [-30,-12,9,27]) this.rect(x+offset,y-30,3,29,wood);
    for (const offset of [-24,15]) {
      this.box(x+offset,y-22,11,14,awake ? "#ffb63b" : "#589ba2");
      this.rect(x+offset+2,y-20,3,6,awake ? "#fff59d" : "#a1dfd1");
      this.rect(x+offset+1,y-16,9,1,ink);
      this.rect(x+offset-2,y-9,15,3,wood);
    }
    this.box(x-8,y-20,16,22,wood);
    this.rect(x-5,y-17,2,16,"#d99255");
    this.rect(x+3,y-10,2,2,straw);
    this.rect(x-10,y+1,20,3,"#86563c");
    this.rect(x-9,y+1,18,1,"#ebbb7e");
    this.box(x+15,y-61,12,23,"#ac6953");
    this.box(x+13,y-65,16,7,"#e3b280");
    this.roof(x,y,dark,mid,light);
    this.gable(x,y,light,awake);
    for (const dx of [-34,32]) {
      this.oval(x+dx,y,8,5,"#447445");
      this.oval(x+dx-1,y-3,6,4,"#79a943");
      this.rect(x+dx-4,y-4,3,2,"#fff4ac");
    }
    if (index%2===0) {
      this.rect(x-19,y-74,2,18,ink);
      this.rect(x-17,y-74,13,8,mid);
      this.rect(x-16,y-73,8,2,light);
    }
  }

  roof(x,y,dark,mid,light) {
    for (let i=0; i<32; i++) {
      const w=39-Math.floor(i*0.51);
      this.rect(x-w,y-26-i,2*w,1,ink);
      if (i>2 && i<30) {
        this.rect(x-w+2,y-26-i,2*w-4,1,i%6===3 ? dark : mid);
        this.rect(x-w+2,y-26-i,3,1,light);
        if (i%6===4) this.rect(x-w+4,y-26-i,w*2-9,1,light);
        for(let k=0;k<4;k++) this.rect(x+5+this.rand(w-8),y-26-i,2,1,dark);
      }
    }
  }

  gable(x,y,light,awake) {
    for (let i=0; i<26; i++) {
      const w=25-i;
      this.rect(x-w,y-22-i,w*2+1,1,ink);
      if(i<21) this.rect(x-w+4,y-22-i,2*w-7,1,i%5 ? "#ffcd81": "#da965b");
      this.rect(x-w+1,y-22-i,2,1,light);
    }
    this.box(x-5,y-36,11,11,awake ? "#ffdf64" : "#74babc");
    this.rect(x,y-35,1,9,ink);
    this.rect(x-4,y-31,9,1,ink);
  }

  robot(x,y,color,waiting) {
    this.oval(x,y+1,12,3,"#99784c");
    this.rect(x-6,y-5,5,6,ink);
    this.rect(x+2,y-5,5,6,ink);
    this.box(x-10,y-12,21,8,color);
    this.box(x-6,y-14,13,12,"#f8e5b3");
    this.rect(x,y-26,2,6,ink);
    this.rect(x-1,y-28,4,4,color);
    this.box(x-10,y-23,21,15,color);
    this.rect(x-7,y-19,15,8,"#24383d");
    for (const dx of [-4,3]) this.rect(x+dx,y-17,3,4,"#abf9d8");
    if (waiting) {
      this.box(x-7,y-49,16,18,"#ffe097");
      this.rect(x-1,y-45,4,6,ink);
      this.rect(x-1,y-37,4,3,ink);
    }
  }

  paint(plots) {
    this.meadow();
    this.paths();
    this.river();
    this.bridge();
    this.forest();
    this.paddocks();
    const sites = [[110,103],[355,103],[110,228],[355,228]];
    const colors = ["#ff7142","#56c3cb","#ec96ab","#ffca56"];
    sites.forEach(([x,y], i) => {
      const plot=plots[i];
      if (!plot) return this.garden(x,y);
      this.cottage(x-9,y,i,plot.working);
      this.robot(x+36,y+7,colors[i],plot.waiting);
    });
  }
}

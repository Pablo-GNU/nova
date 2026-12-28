// Assembly coordinates: x right, y up, z to the rear.
$fn=48;
part="assembly";
speaker=[40,28,10];
// Fixed design limits: plug body up to 13 x 7.8 mm; battery bay 60 x 50 x 8 mm.
clearance=0.4; stem_start=9.1; lean=15; opening=29; hinge_z=22.9;
assert(speaker[0]>=38 && speaker[0]<=40, "speaker length must be 38..40 mm");
assert(speaker[1]>=26 && speaker[1]<=28, "speaker width must be 26..28 mm");
assert(speaker[2]>=8 && speaker[2]<=14, "speaker thickness must be 8..14 mm");
assert(clearance>=0.3 && clearance<=0.5, "clearance must be 0.3..0.5 mm");
chin_front=1.4-speaker[2]-1.3; // speaker front minus floor and face thickness

module cyl(x,y,z,d,h){translate([x,y,z]) cylinder(d=d,h=h);}
module rr(w,h,r){offset(r=r) square([w-2*r,h-2*r],center=true);}
module above_desk(){translate([0,-39.5,0]) rotate([-lean,0,0]) translate([-100,0,-100]) cube([200,250,200]);}
// All outlines use the same corner centres; the bottom centres follow the desk.
module outline_at(z,r=10){hull() for(x=[-26,26], y=[95,-29.5+z*tan(lean)]) translate([x,y]) circle(r=r);}
module slab(z,r){translate([0,0,z]) linear_extrude(0.01) outline_at(z,r);}
module tapered(z1,r1,z2,r2){hull(){slab(z1,r1);slab(z2-0.01,r2);}}
module shape(z,h){tapered(z,10,z+h,10);}
module chin_outline(extra=0){translate([0,-12]) rr(speaker[0]+7.6+extra*2,speaker[1]+4.8+extra*2,9+extra);}
module chin_slab(z,inset){translate([0,0,z]) linear_extrude(0.01) offset(delta=-inset) chin_outline();}
module chin_taper(z1,i1,z2,i2){hull(){chin_slab(z1,i1);chin_slab(z2-0.01,i2);}}
module pocket(){translate([0,-12]) rr(speaker[0]+2*clearance,speaker[1]+2*clearance,7.4);}
module window(){translate([0,53.38]) square([50.56,75.04],center=true);}
module exit_cut(z,h){translate([0,0,z]) linear_extrude(h) hull(){translate([-5,-60]) circle(r=2.5);translate([5,-60]) circle(r=2.5);translate([-5,-22.5]) circle(r=2.5);translate([5,-22.5]) circle(r=2.5);}}
module grooves(z,h){for(x=[-1,1]) translate([x<0?-speaker[0]/2-2.4:speaker[0]/2+0.3,-15,z]) cube([2.1,6,h]);}
module front(){difference(){union(){
 difference(){union(){tapered(-2.5,8.4,-2,9.1); tapered(-2,9.1,-1.3,9.65); tapered(-1.3,9.65,-0.3,10); shape(-0.3,20.8);}
  tapered(-0.3,7.5,20.51,7.5);}
 for(x=[-23.95,23.95],y=[3.5,98]) cyl(x,y,-0.3,6.4,4.5);
 for(x=[-31,31],y=[-22,95]) cyl(x,y,-0.3,6.2,20.8);
 cyl(17.43,97.56,-0.3,6,4.2);
 }
 translate([0,0,-2.51]) linear_extrude(2.23) window();
 // The front mouth is 1.6 mm wider per side, tapering at 45 degrees.
 hull(){translate([0,0,-2.51]) linear_extrude(0.01) offset(delta=1.6) window(); translate([0,0,-0.9]) linear_extrude(0.01) window();}
 translate([0,0,-2.51]) linear_extrude(2.23) chin_outline(0.25);
 for(x=[-23.95,23.95],y=[3.5,98]) cyl(x,y,-1.5,2.7,5.71);
 for(x=[-31,31],y=[-22,95]) cyl(x,y,10.5,2.7,10.01);
 cyl(17.43,97.56,-2.51,2.5,6.42); translate([17.43,97.56,-2.51]) cylinder(d1=4,d2=2.5,h=1.5);
 exit_cut(3,17.51);
 for(x=[-1,1]) translate([x<0?-36:32.4,19.8,19.9]) cube([3.6,6.2,0.61]);
}}
module speaker_chin(){difference(){union(){
 chin_taper(chin_front,2.2,chin_front+0.6,1.3); chin_taper(chin_front+0.6,1.3,chin_front+1.4,0.6); chin_taper(chin_front+1.4,0.6,chin_front+2.4,0.15); chin_taper(chin_front+2.4,0.15,chin_front+3.2,0); translate([0,0,chin_front+3.2]) linear_extrude(2-(chin_front+3.2)) chin_outline(); translate([0,0,-0.3]) linear_extrude(1.5) chin_outline(2.5);
 }
 translate([0,0,chin_front+1.6]) linear_extrude(2.01-(chin_front+1.6)) pocket();
 for(x=[-13.6:3.4:13.6]) translate([x,-12,chin_front-0.01]) linear_extrude(1.62) hull(){translate([0,-9.5]) circle(d=1.8);translate([0,9.5]) circle(d=1.8);}
 grooves(-5,7.01);
 for(x=[-23.95,23.95],y=[3.5,98]) cyl(x,y,-0.31,7.4,1.52);
}}
module lip(){difference(){difference(){tapered(18.5,7.25,20.51,7.25);tapered(18.49,5.75,20.52,5.75);} for(x=[-31,31],y=[-22,95]) cyl(x,y,18.49,7,2.03); exit_cut(18.49,2.03);}}
module crossbar(){union(){translate([0,23,hinge_z]) rotate([0,90,0]) cylinder(r=3,h=52,center=true); translate([0,24.8,(hinge_z+26.1)/2]) cube([52,3.6,26.1-hinge_z],center=true);}}
module leg_shape(){union(){
 for(x=[-1,1]) translate([x*22.25,-5.6,24.05]) linear_extrude(4.1,center=true) rr(7.5,57.2,1);
 crossbar();
 for(s=[-1,1]) scale([s,1,1]) translate([17.5,22,22]) linear_extrude(4.1) difference(){square([1.02,1.02]);circle(r=1);}
 }}
module around_hinge(a){translate([0,23,hinge_z]) rotate([-a,0,0]) translate([0,-23,-hinge_z]) children();}
module trimmed_leg(){intersection(){leg_shape();around_hinge(-opening) above_desk();shape(19,8);}}
module leg(angle=0){around_hinge(angle) difference(){trimmed_leg(); for(x=[-1,1]) translate([x*26.01,23,hinge_z]) rotate([0,-x*90,0]) cylinder(d=2.6,h=10.51);}}
module back(){difference(){union(){
 // Outer face has a 60%-scale version of the front edge treatment.
 shape(20.5,4.28); tapered(24.78,10,25.38,9.79); tapered(25.38,9.79,25.8,9.46); tapered(25.8,9.46,26.1,9.04);
 lip(); translate([-28,18.3,18.3]) cube([56,9.4,2.21]);
 for(x=[-14,14]){cyl(x,-15,3.5,7,17.1);cyl(x,-15,18,10,2.6);} cyl(13.73,3.26,10.5,6,10.1);
 for(x=[-26,26]) difference(){translate([x-0.75,28,15.5]) cube([1.5,60,5.1]);if(x<0) translate([-27,36,15.49]) cube([3,10,5.12]);}
 translate([-25,88,15.5]) cube([50,1.5,5.1]);
 }
 for(x=[-1,1]) translate([x*22.25,-5.05,21.7]) linear_extrude(5) square([8.1,57],center=true);
 translate([0,23,19.6]) linear_extrude(7) square([52.6,7.8],center=true);
 for(a=[0:1:28]) hull(){around_hinge(a) crossbar();around_hinge(a+1) crossbar();}
 translate([0,23,hinge_z]) rotate([0,90,0]) cylinder(r=3.3,h=52.6,center=true);
 for(x=[-1,1]) translate([x*36.01,23,hinge_z]) rotate([0,-x*90,0]) {cylinder(d=5.6,h=3.51); cylinder(d=3.4,h=9.71);}
 for(x=[-31,31],y=[-22,95]){cyl(x,y,20.49,3.4,5.62);cyl(x,y,22.9,6.4,3.21);}
 for(x=[-20,20]){hull(){cyl(x,62,21.7,8.4,2.61);cyl(x,70,21.7,8.4,2.61);} hull(){cyl(x,62,24.29,4.2,1.82);cyl(x,70,24.29,4.2,1.82);}cyl(x,62,24.29,8.4,1.82);}
 cyl(-13.7,3.26,20.49,4.6,5.62);cyl(-13.7,3.26,25.1,8,1.01);cyl(13.73,3.26,10.49,2.5,15.62);
 for(x=[-12:4:12]) translate([x,95,20.49]) linear_extrude(5.62) hull(){translate([0,-3]) circle(d=1.8);translate([0,3]) circle(d=1.8);}
 exit_cut(20.49,5.62);cyl(18.5,-30,24.1,8,2.01);
}}
module boot_button(){union(){cyl(-13.7,3.26,stem_start,4,25.8-stem_start);cyl(-13.7,3.26,19,7,1.2);}}
module fit_test(){difference(){union(){translate([0,31,-1.2]) linear_extrude(1.2) square([60,146],center=true);translate([0,0,0]) linear_extrude(3) difference(){chin_outline();pocket();}}
 translate([0,0,-1.21]) linear_extrude(1.22) window();for(x=[-23.95,23.95],y=[3.5,98]) cyl(x,y,-1.21,3.2,4.22);cyl(17.43,97.56,-1.21,2,1.22);
 grooves(-0.01,3.02);translate([0,50.75,-0.4]) linear_extrude(0.41) difference(){rr(54.5,101.5,3.5);offset(delta=-0.4) rr(54.5,101.5,3.5);}
}}
module print_front(){mirror([1,0,0]) translate([0,0,2.5]) front();}
module print_chin(){mirror([1,0,0]) translate([0,0,-chin_front]) speaker_chin();}
module print_back(){translate([0,0,26.1]) mirror([0,0,1]) back();}
module print_leg(){translate([0,0,26.1]) mirror([0,0,1]) leg();}
module print_button(){mirror([1,0,0]) translate([0,0,-stem_start]) boot_button();}
if(part=="front") print_front(); else if(part=="speaker-chin") print_chin(); else if(part=="back") print_back(); else if(part=="leg") print_leg(); else if(part=="boot-button") print_button(); else if(part=="fit-test") mirror([1,0,0]) translate([0,0,1.2]) fit_test();
else if(part=="asm-leg-5") leg(5); else if(part=="asm-leg-10") leg(10); else if(part=="asm-leg-15") leg(15); else if(part=="asm-leg-20") leg(20); else if(part=="asm-leg-25") leg(25);
else if(part=="asm-front") front(); else if(part=="asm-speaker-chin") speaker_chin(); else if(part=="asm-back") back(); else if(part=="asm-leg") leg(); else if(part=="asm-leg-open") leg(opening); else if(part=="asm-boot-button") boot_button();
else {color("lightgrey") front();color("darkgrey") speaker_chin();color("grey") back();color("orange") leg();color("blue") boot_button();}

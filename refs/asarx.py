import json,struct,sys,os
src,dst=sys.argv[1],sys.argv[2]; f=open(src,'rb')
_,hsize=struct.unpack('<II',f.read(8)); _,jlen=struct.unpack('<II',f.read(8))
hdr=json.loads(f.read(jlen)); base=8+hsize
def walk(node,path):
    for k,v in node.get('files',{}).items():
        p=os.path.join(path,k)
        if 'files' in v: os.makedirs(p,exist_ok=True); walk(v,p)
        elif v.get('unpacked') or 'link' in v: continue
        else:
            f.seek(base+int(v['offset'])); open(p,'wb').write(f.read(v['size']))
walk(hdr,dst)

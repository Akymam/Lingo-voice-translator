# Cuts the clean voice (Kokoro) in two: "front" reads the words and plans the melody (light, stays on the processor, the speech library runs it),
# "tail" makes the sound of that plan (heavy, for the video card). The library only knows one output, so front puts its plan into one row of numbers: T, asr 512*T, f0 2*T, n 2*T, style 128.
# split_voice.py model.onnx folder (needs the Python packages onnx and numpy)
import sys
import onnx, numpy as np
from onnx import helper as h, numpy_helper as nh, TensorProto as TP
SRC,OUT=sys.argv[1],sys.argv[2]
m=onnx.load(SRC); g=m.graph; CUT={'/MatMul_1_output_0':'asr','/If_output_0':'f0','/If_1_output_0':'n','/Slice_2_output_0':'s'}
own={o:i for i,n in enumerate(g.node) for o in n.output}
def reads(n):
    r=[x for x in n.input if x]
    for a in n.attribute:
        if a.type==onnx.AttributeProto.GRAPH: made={o for k in a.g.node for o in k.output}|{i.name for i in a.g.initializer}; r+=[x for k in a.g.node for x in reads(k) if x not in made]+[o.name for o in a.g.output if o.name not in made]
    return r
def part(ends,stop):
    seen=set(); todo=list(ends); names=set()
    while todo:
        x=todo.pop(); names.add(x)
        if x in stop or x not in own or own[x] in seen: continue
        seen.add(own[x]); todo+=reads(g.node[own[x]])
    return [g.node[i] for i in sorted(seen)],[i for i in g.initializer if i.name in names]
def save(nodes,ini,ins,outs,name,meta):
    q=h.make_model(h.make_graph(nodes,name,ins,outs,ini),opset_imports=list(m.opset_import),ir_version=m.ir_version)
    if meta: q.metadata_props.extend(m.metadata_props)
    onnx.checker.check_model(q); onnx.save(q,f'{OUT}\\{name}.onnx'); print(name,len(nodes),'nodes',round(q.ByteSize()/1e6,1),'MB')
second=g.output[1].name
nodes,ini=part(list(CUT)+[second],set())
c=lambda n,v: nh.from_array(np.array(v,dtype=np.int64),n); ini=ini+[c('cut_row',[-1]),c('cut_t',[2])]
extra=[h.make_node('Shape',['/MatMul_1_output_0'],['cut_shape']),h.make_node('Gather',['cut_shape','cut_t'],['cut_T']),h.make_node('Cast',['cut_T'],['cut_head'],to=TP.FLOAT)]
for k,v in CUT.items(): extra.append(h.make_node('Reshape',[k,'cut_row'],['cut_'+v]))
extra.append(h.make_node('Concat',['cut_head','cut_asr','cut_f0','cut_n','cut_s'],['audio'],axis=0))
save(nodes+extra,ini,list(g.input),[h.make_tensor_value_info('audio',TP.FLOAT,['plan']),g.output[1]],'front',True)
nodes,ini=part(['audio'],set(CUT)); f=TP.FLOAT
ren=lambda n:[CUT.get(x,x) for x in n.input]
out=[]
for n in nodes: k=onnx.NodeProto(); k.CopyFrom(n); i=ren(n); del k.input[:]; k.input.extend(i); out.append(k)
# The video card cannot do a doubling of the length (ConvTranspose) where every channel stands alone. The same: zeros between the numbers, then an ordinary convolution with the weights back to front.
ini={i.name:i for i in ini}; own2={o:n for n in out for o in n.output}; new=[]
def const(x):
    while x in own2 and own2[x].op_type=='Identity': x=own2[x].input[0]
    return nh.to_array(ini[x]) if x in ini else nh.to_array(own2[x].attribute[0].t)
for n in out:
    a={x.name:h.get_attribute_value(x) for x in n.attribute}
    if n.op_type!='ConvTranspose' or a.get('group',1)==1:
        if n.op_type=='ConvTranspose': print('stays',n.name,a,const(n.input[1]).shape)
        new.append(n); continue
    w=const(n.input[1]); print('changed',n.name,a,w.shape); assert w.shape[1:]==(1,3) and a['strides']==[2] and a['pads']==[1,1] and a['output_padding']==[1] and a['group']==w.shape[0]; o=n.output[0]
    for k,v in dict(ax=np.array([3],dtype=np.int64),pad=np.array([0,0,0,0,0,0,0,1],dtype=np.int64),sh=np.array([0,w.shape[0],-1],dtype=np.int64),w=w[:,:,::-1].copy()).items(): ini[o+k]=nh.from_array(v,o+k)
    new+=[h.make_node('Unsqueeze',[n.input[0],o+'ax'],[o+'1']),h.make_node('Pad',[o+'1',o+'pad'],[o+'2']),h.make_node('Reshape',[o+'2',o+'sh'],[o+'3']),h.make_node('Conv',[o+'3',o+'w']+list(n.input[2:]),[o],name=n.name,kernel_shape=[3],pads=[1,1],strides=[1],dilations=[1],group=w.shape[0])]
out=new; ini=list(ini.values())
save(out,ini,[h.make_tensor_value_info('asr',f,[1,512,'t']),h.make_tensor_value_info('f0',f,[1,'u']),h.make_tensor_value_info('n',f,[1,'u']),h.make_tensor_value_info('s',f,[1,128])],[h.make_tensor_value_info('audio',f,['a'])],'tail',False)
